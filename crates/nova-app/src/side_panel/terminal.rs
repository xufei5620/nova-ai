//! 终端：在工作文件夹里运行命令。画面由 `alacritty_terminal` 解析，这里负责显示和输入。

use std::{
    borrow::Cow,
    collections::HashMap,
    ops::Range,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use alacritty_terminal::{
    Term,
    event::{Event, EventListener, WindowSize},
    event_loop::{EventLoop, EventLoopSender, Msg},
    grid::{Dimensions, Scroll},
    index::{Column, Point as GridPoint, Side},
    selection::{Selection, SelectionType},
    sync::FairMutex,
    term::{Config, Osc52, TermMode, cell::Flags, viewport_to_point},
    tty,
    vte::ansi::{Color, CursorShape, NamedColor, Rgb},
};
use futures_channel::mpsc::{UnboundedSender, unbounded};
use futures_util::{FutureExt as _, StreamExt as _};
use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _,
        button::Button,
        menu::{ContextMenuExt as _, PopupMenuItem},
    },
    prelude::*,
    *,
};
use nova_core::tr;

const CONTEXT: &str = "Terminal";
const FONT_SIZE: Pixels = px(13.);
const LINE_HEIGHT: Pixels = px(19.);
const PADDING: Pixels = px(8.);
/// 一打开就结束的，多半是启动不了，留着画面让用户看到原因。
const TOO_SHORT: Duration = Duration::from_secs(2);

/// 组件库把这些键用来切换焦点和复制，终端里要原样交给正在运行的程序。
pub fn init(cx: &mut App) {
    let keys = ["tab", "shift-tab", "ctrl-c", "escape"];
    cx.bind_keys(keys.map(|key| KeyBinding::new(key, NoAction {}, Some(CONTEXT))));
}

#[derive(Clone)]
struct Listener(UnboundedSender<Event>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let _ = self.0.unbounded_send(event);
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Grid {
    cols: usize,
    lines: usize,
    cell: Pixels,
}

impl Grid {
    fn window_size(self) -> WindowSize {
        WindowSize {
            num_lines: self.lines as u16,
            num_cols: self.cols as u16,
            cell_width: f32::from(self.cell) as u16,
            cell_height: f32::from(LINE_HEIGHT) as u16,
        }
    }
}

impl Dimensions for Grid {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

pub enum TerminalEvent {
    /// 用户输入 exit 结束了。
    Closed,
}

impl EventEmitter<TerminalEvent> for Terminal {}

struct Running {
    term: Arc<FairMutex<Term<Listener>>>,
    sender: EventLoopSender,
    started: Instant,
    _events: Task<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.sender.send(Msg::Shutdown);
    }
}

pub struct Terminal {
    folder: Option<PathBuf>,
    running: Option<Running>,
    /// 为什么没在运行。
    stopped: Option<SharedString>,
    focus: FocusHandle,
    grid: Grid,
    /// 文字区域的左上角和大小，鼠标位置按它换算。
    area: Bounds<Pixels>,
    /// 输入法还没确定的字。
    composing: String,
    selecting: bool,
    /// 触控板滚动不足一行的部分。
    scrolled: f32,
}

/// 一段样式相同的文字，从第几列开始。
struct Piece {
    line: usize,
    column: usize,
    cells: usize,
    text: String,
    wide: bool,
    color: Hsla,
    background: Option<Hsla>,
    flags: Flags,
}

/// 画一帧要用的全部内容。
struct Frame {
    pieces: Vec<Piece>,
    cursor: Option<(usize, usize, bool, CursorShape)>,
    selected: Vec<(usize, Range<usize>)>,
    composing: String,
}

/// 用哪个命令行程序。返回 `None` 时用系统默认的。
fn shell() -> Option<tty::Shell> {
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot")?;
        let path = PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        // 程序路径原样拼进命令行，要自己加引号。
        path.is_file()
            .then(|| tty::Shell::new(format!("\"{}\"", path.display()), vec!["-NoLogo".into()]))
    }
    #[cfg(not(windows))]
    None
}

impl Terminal {
    pub fn new(folder: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            folder,
            running: None,
            stopped: None,
            focus: cx.focus_handle(),
            grid: Grid {
                cols: 80,
                lines: 24,
                cell: px(8.),
            },
            area: Bounds::default(),
            composing: String::new(),
            selecting: false,
            scrolled: 0.,
        };
        this.start(cx);
        this
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.running = None;
        self.stopped = None;
        match self.spawn(cx) {
            Ok(running) => self.running = Some(running),
            Err(error) => {
                let title = tr("打不开终端", "Cannot open a terminal");
                self.stopped = Some(format!("{title}: {error}").into());
            }
        }
        cx.notify();
    }

    fn spawn(&self, cx: &mut Context<Self>) -> std::io::Result<Running> {
        let folder = self.folder.clone().filter(|folder| folder.is_dir());
        let env = [("TERM", "xterm-256color"), ("COLORTERM", "truecolor")];
        let options = tty::Options {
            shell: shell(),
            working_directory: folder.or_else(dirs::home_dir),
            env: HashMap::from(env.map(|(key, value)| (key.into(), value.into()))),
            ..Default::default()
        };
        let pty = tty::new(&options, self.grid.window_size(), 0)?;
        let (events, mut inbox) = unbounded();
        let config = Config {
            // 程序不能自己读写剪贴板。
            osc52: Osc52::Disabled,
            ..Default::default()
        };
        let listener = Listener(events);
        let term = Term::new(config, &self.grid, listener.clone());
        let term = Arc::new(FairMutex::new(term));
        let event_loop = EventLoop::new(term.clone(), listener, pty, true, false)?;
        let sender = event_loop.channel();
        event_loop.spawn();
        let task = cx.spawn(async move |this, cx| {
            while let Some(first) = inbox.next().await {
                let mut batch = vec![first];
                while let Some(Some(event)) = inbox.next().now_or_never() {
                    batch.push(event);
                }
                let done = this.update(cx, |this, cx| {
                    for event in batch {
                        this.on_event(event, cx);
                    }
                    cx.notify();
                });
                if done.is_err() {
                    return;
                }
            }
        });
        Ok(Running {
            term,
            sender,
            started: Instant::now(),
            _events: task,
        })
    }

    fn on_event(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::PtyWrite(text) => self.write(text.into_bytes()),
            Event::TextAreaSizeRequest(format) => {
                self.write(format(self.grid.window_size()).into_bytes())
            }
            Event::ColorRequest(index, format) => {
                let rgb = Palette::new(cx).indexed(index).to_rgb();
                let part = |value: f32| (value * 255.).round() as u8;
                let rgb = Rgb {
                    r: part(rgb.r),
                    g: part(rgb.g),
                    b: part(rgb.b),
                };
                self.write(format(rgb).into_bytes());
            }
            Event::Exit => {
                let started = self.running.as_ref().map(|running| running.started);
                if started.is_some_and(|started| started.elapsed() < TOO_SHORT) {
                    self.stopped = Some(tr("终端已经结束", "The terminal has ended").into());
                } else if started.is_some() {
                    cx.emit(TerminalEvent::Closed);
                }
            }
            _ => {}
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        if let Some(running) = &self.running {
            let _ = running.sender.send(Msg::Input(bytes.into()));
        }
    }

    /// 用户输入的内容。看着前面的记录时跳回最后一行。
    fn input(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        if let Some(running) = &self.running {
            let mut term = running.term.lock();
            term.scroll_display(Scroll::Bottom);
            term.selection = None;
        }
        self.write(bytes);
    }

    fn mode(&self) -> TermMode {
        let running = self.running.as_ref();
        running.map_or(TermMode::empty(), |running| *running.term.lock().mode())
    }

    fn selected_text(&self) -> Option<String> {
        let text = self.running.as_ref()?.term.lock().selection_to_string()?;
        (!text.is_empty()).then_some(text)
    }

    fn copy(&self, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.selected_text() else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        if let Some(running) = &self.running {
            running.term.lock().selection = None;
        }
        cx.notify();
        true
    }

    fn paste_clipboard(&self, cx: &mut Context<Self>) {
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        if let Some(text) = text {
            self.input(pasted(&text, self.mode()));
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        // 输入法正在选字，按键归它。
        if !self.composing.is_empty() {
            return;
        }
        let key = &event.keystroke;
        let modifiers = key.modifiers;
        let handled = match key.key.as_str() {
            "c" if modifiers.control && !modifiers.alt => {
                // 选中了文字时是复制，否则是中断正在运行的命令。
                if !self.copy(cx) && !modifiers.shift {
                    self.input(&b"\x03"[..]);
                }
                true
            }
            "v" if modifiers.control && !modifiers.alt => {
                self.paste_clipboard(cx);
                true
            }
            "insert" if modifiers.shift => {
                self.paste_clipboard(cx);
                true
            }
            "enter" if self.stopped.is_some() => {
                self.start(cx);
                true
            }
            _ => match key_bytes(key, self.mode()) {
                Some(bytes) => {
                    self.input(bytes);
                    true
                }
                None => false,
            },
        };
        if handled {
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// 鼠标在哪一格，以及偏左还是偏右。
    fn cell_at(&self, position: Point<Pixels>) -> (GridPoint<usize>, Side) {
        let offset = position - self.area.origin;
        let x = f32::from(offset.x).max(0.) / f32::from(self.grid.cell);
        let y = f32::from(offset.y).max(0.) / f32::from(LINE_HEIGHT);
        let side = if x.fract() < 0.5 {
            Side::Left
        } else {
            Side::Right
        };
        let column = (x as usize).min(self.grid.cols - 1);
        let line = (y as usize).min(self.grid.lines - 1);
        (GridPoint::new(line, Column(column)), side)
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let (cell, side) = self.cell_at(event.position);
        let Some(running) = &self.running else {
            return;
        };
        let kind = match event.click_count {
            1 => SelectionType::Simple,
            2 => SelectionType::Semantic,
            _ => SelectionType::Lines,
        };
        let mut term = running.term.lock();
        let point = viewport_to_point(term.grid().display_offset(), cell);
        term.selection = Some(Selection::new(kind, point, side));
        self.selecting = true;
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if !self.selecting {
            return;
        }
        let (cell, side) = self.cell_at(event.position);
        if let Some(running) = &self.running {
            let mut term = running.term.lock();
            let point = viewport_to_point(term.grid().display_offset(), cell);
            if let Some(selection) = &mut term.selection {
                selection.update(point, side);
            }
        }
        cx.notify();
    }

    fn on_scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(LINE_HEIGHT).y;
        self.scrolled += f32::from(delta) / f32::from(LINE_HEIGHT);
        let lines = self.scrolled.trunc() as i32;
        self.scrolled -= lines as f32;
        if lines == 0 {
            return;
        }
        let (mode, up) = (self.mode(), lines > 0);
        let count = lines.unsigned_abs() as usize;
        if mode.contains(TermMode::SGR_MOUSE) && mode.intersects(TermMode::MOUSE_MODE) {
            let (cell, _) = self.cell_at(event.position);
            let button = if up { 64 } else { 65 };
            let report = format!("\x1b[<{button};{};{}M", cell.column.0 + 1, cell.line + 1);
            self.write(report.repeat(count).into_bytes());
        } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            let key = if up { "up" } else { "down" };
            let arrow = key_bytes(&Keystroke::parse(key).unwrap_or_default(), mode);
            self.write(arrow.unwrap_or_default().repeat(count));
        } else if let Some(running) = &self.running {
            running.term.lock().scroll_display(Scroll::Delta(lines));
        }
        cx.notify();
    }

    /// 按现在的大小调整行列数。
    fn fit(&mut self, bounds: Bounds<Pixels>, cell: Pixels) {
        self.area = bounds;
        let count = |space: Pixels, each: Pixels| (space / each).floor().max(2.) as usize;
        let grid = Grid {
            cols: count(bounds.size.width, cell).min(1000),
            lines: count(bounds.size.height, LINE_HEIGHT).min(1000),
            cell,
        };
        if grid == self.grid {
            return;
        }
        self.grid = grid;
        if let Some(running) = &self.running {
            running.term.lock().resize(grid);
            let _ = running.sender.send(Msg::Resize(grid.window_size()));
        }
    }

    fn frame(&self, cx: &App) -> Frame {
        let mut frame = Frame {
            pieces: Vec::new(),
            cursor: None,
            selected: Vec::new(),
            composing: self.composing.clone(),
        };
        let Some(running) = &self.running else {
            return frame;
        };
        let palette = Palette::new(cx);
        let term = running.term.lock();
        let content = term.renderable_content();
        let offset = content.display_offset as i32;
        for cell in content.display_iter {
            let (line, column) = ((cell.point.line.0 + offset) as usize, cell.point.column.0);
            if content
                .selection
                .is_some_and(|range| range.contains(cell.point))
            {
                match frame.selected.last_mut() {
                    Some((known, columns)) if *known == line => columns.end = column + 1,
                    _ => frame.selected.push((line, column..column + 1)),
                }
            }
            let spacer = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
            if cell.flags.intersects(spacer) {
                continue;
            }
            let inverse = cell.flags.contains(Flags::INVERSE);
            let (mut color, mut back) = (palette.color(cell.fg), palette.color(cell.bg));
            if inverse {
                std::mem::swap(&mut color, &mut back);
            }
            if cell.flags.contains(Flags::DIM) {
                color = color.opacity(0.65);
            }
            let filled = inverse || cell.bg != Color::Named(NamedColor::Background);
            let background = filled.then_some(back);
            let hidden = cell.flags.contains(Flags::HIDDEN) || cell.c == '\t';
            let char = if hidden { ' ' } else { cell.c };
            let look = Flags::BOLD | Flags::ITALIC | Flags::ALL_UNDERLINES | Flags::STRIKEOUT;
            let flags = cell.flags & look;
            // 空白没有内容可画，省下来，每行末尾的空格最多。
            if char == ' ' && background.is_none() && flags.is_empty() {
                continue;
            }
            let wide = cell.flags.contains(Flags::WIDE_CHAR);
            let extra = cell.zerowidth().unwrap_or_default();
            if let Some(last) = frame.pieces.last_mut()
                && !wide
                && !last.wide
                && extra.is_empty()
                && last.line == line
                && last.column + last.cells == column
                && last.color == color
                && last.background == background
                && last.flags == flags
            {
                last.text.push(char);
                last.cells += 1;
                continue;
            }
            let combined = !extra.is_empty();
            frame.pieces.push(Piece {
                line,
                column,
                cells: if wide { 2 } else { 1 },
                text: std::iter::once(char).chain(extra.iter().copied()).collect(),
                // 带附加符号的字也单独画，免得后面的字错位。
                wide: wide || combined,
                color,
                background,
                flags,
            });
        }
        let cursor = content.cursor;
        let line = cursor.point.line.0 + offset;
        if cursor.shape != CursorShape::Hidden && (0..self.grid.lines as i32).contains(&line) {
            let wide = term.grid()[cursor.point].flags.contains(Flags::WIDE_CHAR);
            let column = cursor.point.column.0;
            frame.cursor = Some((line as usize, column, wide, cursor.shape));
        }
        frame
    }

    fn cursor_bounds(&self, cx: &App) -> Option<Bounds<Pixels>> {
        let (line, column, ..) = self.frame(cx).cursor?;
        let origin = point(self.grid.cell * column as f32, LINE_HEIGHT * line as f32);
        Some(Bounds::new(
            self.area.origin + origin,
            size(self.grid.cell, LINE_HEIGHT),
        ))
    }
}

impl Frame {
    fn paint(
        self,
        bounds: Bounds<Pixels>,
        cell: Pixels,
        focused: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let theme = cx.theme();
        let (caret, selection) = (theme.caret, theme.selection);
        let (foreground, background) = (theme.foreground, theme.background);
        let base = font(theme.mono_font_family.clone());
        let at = |line: usize, column: usize| {
            bounds.origin + point(cell * column as f32, LINE_HEIGHT * line as f32)
        };
        let area = |line, column, cells: usize| {
            Bounds::new(at(line, column), size(cell * cells as f32, LINE_HEIGHT))
        };
        for piece in &self.pieces {
            if let Some(color) = piece.background {
                window.paint_quad(fill(area(piece.line, piece.column, piece.cells), color));
            }
        }
        for (line, columns) in &self.selected {
            window.paint_quad(fill(area(*line, columns.start, columns.len()), selection));
        }
        for piece in self.pieces {
            let mut font = base.clone();
            if piece.flags.contains(Flags::BOLD) {
                font.weight = FontWeight::BOLD;
            }
            if piece.flags.contains(Flags::ITALIC) {
                font.style = FontStyle::Italic;
            }
            let underlined = piece.flags.intersects(Flags::ALL_UNDERLINES);
            let run = TextRun {
                len: piece.text.len(),
                font,
                color: piece.color,
                background_color: None,
                underline: underlined.then(|| UnderlineStyle {
                    thickness: px(1.),
                    color: Some(piece.color),
                    wavy: piece.flags.contains(Flags::UNDERCURL),
                }),
                strikethrough: piece
                    .flags
                    .contains(Flags::STRIKEOUT)
                    .then(|| StrikethroughStyle {
                        thickness: px(1.),
                        color: Some(piece.color),
                    }),
            };
            let force = (!piece.wide).then_some(cell);
            let origin = at(piece.line, piece.column);
            let text = window.text_system();
            let shaped = text.shape_line(piece.text.into(), FONT_SIZE, &[run], force);
            let _ = shaped.paint(origin, LINE_HEIGHT, TextAlign::Left, None, window, cx);
        }
        let Some((line, column, wide, shape)) = self.cursor else {
            return;
        };
        let place = area(line, column, if wide { 2 } else { 1 });
        if !self.composing.is_empty() {
            let run = TextRun {
                len: self.composing.len(),
                font: base,
                color: foreground,
                background_color: None,
                underline: Some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(foreground),
                    wavy: false,
                }),
                strikethrough: None,
            };
            let text = window.text_system();
            let shaped = text.shape_line(self.composing.into(), FONT_SIZE, &[run], None);
            let covered = Bounds::new(place.origin, size(shaped.width(), LINE_HEIGHT));
            window.paint_quad(fill(covered, background));
            let _ = shaped.paint(place.origin, LINE_HEIGHT, TextAlign::Left, None, window, cx);
            return;
        }
        let quad = match shape {
            _ if !focused => outline(place, caret, BorderStyle::Solid),
            CursorShape::Beam => fill(Bounds::new(place.origin, size(px(2.), LINE_HEIGHT)), caret),
            CursorShape::Underline => {
                let origin = place.origin + point(px(0.), LINE_HEIGHT - px(2.));
                fill(Bounds::new(origin, size(place.size.width, px(2.))), caret)
            }
            // 半透明，底下的字还看得见。
            _ => fill(place, caret.opacity(0.5)),
        };
        window.paint_quad(quad);
    }
}

/// 粘贴的内容。程序支持时标明这是粘贴的，多行也不会逐行执行。
fn pasted(text: &str, mode: TermMode) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if mode.contains(TermMode::BRACKETED_PASTE) {
        format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")).into_bytes()
    } else {
        text.into_bytes()
    }
}

/// 按键对应的控制序列。普通文字返回 `None`，由输入法那一路送来。
fn key_bytes(key: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let modifiers = key.modifiers;
    let code = 1
        + u8::from(modifiers.shift)
        + 2 * u8::from(modifiers.alt)
        + 4 * u8::from(modifiers.control);
    let letter = |letter: char| {
        if code > 1 {
            format!("\x1b[1;{code}{letter}")
        } else if mode.contains(TermMode::APP_CURSOR) {
            format!("\x1bO{letter}")
        } else {
            format!("\x1b[{letter}")
        }
    };
    let number = |number: u8| {
        if code > 1 {
            format!("\x1b[{number};{code}~")
        } else {
            format!("\x1b[{number}~")
        }
    };
    let function = |letter: char| {
        if code > 1 {
            format!("\x1b[1;{code}{letter}")
        } else {
            format!("\x1bO{letter}")
        }
    };
    let alt = if modifiers.alt { "\x1b" } else { "" };
    let text = match key.key.as_str() {
        "enter" => format!("{alt}\r"),
        "tab" if modifiers.shift => "\x1b[Z".into(),
        "tab" => "\t".into(),
        "escape" => "\x1b".into(),
        "backspace" if modifiers.control => format!("{alt}\x08"),
        "backspace" => format!("{alt}\x7f"),
        "up" => letter('A'),
        "down" => letter('B'),
        "right" => letter('C'),
        "left" => letter('D'),
        "home" => letter('H'),
        "end" => letter('F'),
        "insert" => number(2),
        "delete" => number(3),
        "pageup" => number(5),
        "pagedown" => number(6),
        "f1" => function('P'),
        "f2" => function('Q'),
        "f3" => function('R'),
        "f4" => function('S'),
        "f5" => number(15),
        "f6" => number(17),
        "f7" => number(18),
        "f8" => number(19),
        "f9" => number(20),
        "f10" => number(21),
        "f11" => number(23),
        "f12" => number(24),
        // 有些键盘用 Ctrl+Alt 输入符号，这时是普通文字。
        _ if modifiers.control && modifiers.alt && key.key_char.is_some() => return None,
        name if modifiers.control => {
            let byte = match name {
                "space" | "@" | "2" => 0,
                "[" => 27,
                "\\" => 28,
                "]" => 29,
                "^" | "6" => 30,
                "_" | "-" | "/" => 31,
                _ => match name.as_bytes() {
                    [byte] if byte.is_ascii_alphabetic() => byte.to_ascii_lowercase() - b'a' + 1,
                    _ => return None,
                },
            };
            format!("{alt}{}", byte as char)
        }
        name if modifiers.alt => {
            let typed = key.key_char.as_deref().unwrap_or(name);
            if typed.chars().count() != 1 {
                return None;
            }
            format!("\x1b{typed}")
        }
        _ => return None,
    };
    Some(text.into_bytes())
}

/// 终端的颜色。深浅两套，底色和文字色跟随界面。
struct Palette {
    ansi: &'static [u32; 16],
    foreground: Hsla,
    background: Hsla,
    cursor: Hsla,
}

const DARK: [u32; 16] = [
    0x3b4048, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xc8ccd4, 0x7f848e,
    0xf0868e, 0xaed992, 0xf2d08f, 0x7fc1ff, 0xd894ec, 0x6fcbd6, 0xffffff,
];
/// 浅色背景上，程序当成白色输出的字也要看得清。
const LIGHT: [u32; 16] = [
    0x24292f, 0xc4232c, 0x1a7f37, 0x8a5a00, 0x0859c6, 0x8250df, 0x1b7c83, 0x6e7781, 0x57606a,
    0xa40e26, 0x116329, 0x6f4a00, 0x0550ae, 0x6639ba, 0x0f6269, 0x424a53,
];

impl Palette {
    fn new(cx: &App) -> Self {
        let theme = cx.theme();
        Self {
            ansi: if theme.is_dark() { &DARK } else { &LIGHT },
            foreground: theme.foreground,
            background: theme.background,
            cursor: theme.caret,
        }
    }

    fn color(&self, color: Color) -> Hsla {
        match color {
            Color::Named(name) => self.indexed(name as usize),
            Color::Spec(Rgb { r, g, b }) => from_bytes(r, g, b),
            Color::Indexed(index) => self.indexed(index as usize),
        }
    }

    fn indexed(&self, index: usize) -> Hsla {
        match index {
            0..16 => rgb(self.ansi[index]).into(),
            16..232 => {
                let level = |step: usize| if step == 0 { 0 } else { (55 + step * 40) as u8 };
                let index = index - 16;
                from_bytes(level(index / 36), level(index / 6 % 6), level(index % 6))
            }
            232..256 => {
                let gray = (8 + (index - 232) * 10) as u8;
                from_bytes(gray, gray, gray)
            }
            256 => self.foreground,
            257 => self.background,
            258 => self.cursor,
            // 暗一些的基本色。
            259..267 => Hsla::from(rgb(self.ansi[index - 259])).opacity(0.65),
            _ => self.foreground,
        }
    }
}

fn from_bytes(r: u8, g: u8, b: u8) -> Hsla {
    rgb(u32::from_be_bytes([0, r, g, b])).into()
}

impl EntityInputHandler for Terminal {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self.composing.encode_utf16().count();
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let len = self.composing.encode_utf16().count();
        (len > 0).then_some(0..len)
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.composing.clear();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composing.clear();
        if !text.is_empty() {
            self.input(text.replace('\n', "\r").into_bytes());
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composing = text.into();
        cx.notify();
    }

    /// 输入法的候选框跟着光标。
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.cursor_bounds(cx)
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for Terminal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (measured, painted) = (cx.entity(), cx.entity());
        let focus = self.focus.clone();
        let screen = canvas(
            move |bounds, window, cx| {
                let font = font(cx.theme().mono_font_family.clone());
                let text = window.text_system();
                let cell = text.ch_advance(text.resolve_font(&font), FONT_SIZE);
                let cell = cell.unwrap_or(px(8.));
                measured.update(cx, |this, cx| {
                    this.fit(bounds, cell);
                    (this.frame(cx), cell)
                })
            },
            move |bounds, (frame, cell), window, cx| {
                let focused = focus.is_focused(window);
                let handler = ElementInputHandler::new(bounds, painted);
                window.handle_input(&focus, handler, cx);
                frame.paint(bounds, cell, focused, window, cx);
            },
        )
        .size_full();
        let stopped = self.stopped.clone().map(|reason| {
            div()
                .px_3()
                .py_2()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(reason)
                .child(
                    Button::new("restart-terminal")
                        .outline()
                        .small()
                        .label(tr("重新打开", "Open again"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.start(cx);
                            this.focus(window, cx);
                        })),
                )
        });
        let menu = cx.weak_entity();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("terminal")
                    .key_context(CONTEXT)
                    .track_focus(&self.focus)
                    .flex_1()
                    .min_h_0()
                    .p(PADDING)
                    .overflow_hidden()
                    .cursor_text()
                    .on_key_down(cx.listener(|this, event, _, cx| this.on_key(event, cx)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event, window, cx| {
                            this.focus(window, cx);
                            this.on_mouse_down(event, cx);
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, event, _, cx| this.on_mouse_move(event, cx)))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.selecting = false),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.selecting = false),
                    )
                    .on_scroll(cx.listener(|this, event, _, cx| this.on_scroll(event, cx)))
                    .child(screen)
                    .context_menu(move |popup, _, _| {
                        let (copy, paste) = (menu.clone(), menu.clone());
                        popup
                            .item(PopupMenuItem::new(tr("复制", "Copy")).on_click(
                                move |_, _, cx| {
                                    let _ = copy.update(cx, |this, cx| this.copy(cx));
                                },
                            ))
                            .item(PopupMenuItem::new(tr("粘贴", "Paste")).on_click(
                                move |_, window, cx| {
                                    let _ = paste.update(cx, |this, cx| {
                                        this.paste_clipboard(cx);
                                        this.focus(window, cx);
                                    });
                                },
                            ))
                    }),
            )
            .children(stopped)
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, time::Duration};

    use alacritty_terminal::term::TermMode;
    use gpui_kit::{
        AppContext as _, Keystroke, TestAppContext, base::Root, test::TestWindowExt as _,
    };

    use super::{Terminal, key_bytes, pasted};

    #[test]
    fn keys_become_control_sequences() {
        let bytes = |key: &'static str| {
            let bytes = key_bytes(&Keystroke::parse(key).unwrap(), TermMode::empty());
            bytes.map(|bytes| String::from_utf8(bytes).unwrap())
        };
        assert_eq!(bytes("up").as_deref(), Some("\x1b[A"));
        assert_eq!(bytes("ctrl-right").as_deref(), Some("\x1b[1;5C"));
        assert_eq!(bytes("ctrl-d").as_deref(), Some("\x04"));
        assert_eq!(bytes("shift-tab").as_deref(), Some("\x1b[Z"));
        assert_eq!(bytes("a"), None, "文字走输入法那一路");
        let app = key_bytes(&Keystroke::parse("up").unwrap(), TermMode::APP_CURSOR);
        assert_eq!(app.as_deref(), Some(&b"\x1bOA"[..]));
    }

    #[test]
    fn pasted_text_cannot_end_the_paste() {
        let plain = pasted("a\r\nb\n", TermMode::empty());
        assert_eq!(plain, b"a\rb\r");
        let marked = pasted("a\x1b[201~b", TermMode::BRACKETED_PASTE);
        assert_eq!(marked, b"\x1b[200~a[201~b\x1b[201~");
    }

    #[gpui_kit::test]
    fn runs_commands_in_the_folder(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            super::init(cx);
        });
        let folder = std::env::temp_dir().join(format!("nova-terminal-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let mut view = None;
        let window = cx.add_window(|window, cx| {
            let terminal = cx.new(|cx| Terminal::new(Some(folder.clone()), cx));
            terminal.read(cx).focus.clone().focus(window, cx);
            view = Some(terminal.clone());
            Root::new(terminal, window, cx)
        });
        let view = view.unwrap();
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.input("echo 你好 > made.txt", cx);
            window.press("enter", cx);
        })
        .unwrap();
        // 系统的命令行程序启动要一点时间，在 Windows 上更久。
        let made = folder.join("made.txt");
        for _ in 0..600 {
            cx.run_until_parked();
            if fs::metadata(&made).is_ok_and(|data| data.len() > 0) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(made.is_file(), "命令在工作文件夹里运行");
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            let pieces = view.frame(cx).pieces;
            let text: String = pieces.into_iter().map(|piece| piece.text).collect();
            assert!(text.contains("made.txt"), "{text}");
        });
        view.update(cx, |view, _| view.running = None);
        // 命令行程序退出后，Windows 才允许删除它所在的文件夹。
        let _ = fs::remove_dir_all(&folder);
    }
}

use futures_executor::block_on;
use gpui_kit::{Entity, TestAppContext};
use nova_bots::{Bot, NOVA};
use nova_store::Store;

use super::Bots;

fn open(store: &Store, cx: &mut TestAppContext) -> Entity<Bots> {
    cx.executor().allow_parking();
    let bots = cx.update(|cx| gpui_kit::AppContext::new(cx, |cx| Bots::new(store.clone(), cx)));
    // 读取在真实的存储线程上，排在它后面的写完时它也读完了。
    block_on(store.flush()).unwrap().unwrap();
    cx.run_until_parked();
    bots
}

fn names(bots: &Entity<Bots>, cx: &TestAppContext) -> Vec<String> {
    bots.read_with(cx, |bots, _| {
        bots.all().into_iter().map(|bot| bot.name).collect()
    })
}

#[gpui_kit::test]
fn keeps_changes_after_a_restart(cx: &mut TestAppContext) {
    let store = Store::in_memory().unwrap();
    let bots = open(&store, cx);
    let built_in = names(&bots, cx);
    let bot = |name: &str| Bot {
        name: name.into(),
        instructions: "做".into(),
        ..Bot::default()
    };
    let (first, second) = bots.update(cx, |bots, cx| {
        let first = bots.save(bot("周报"), cx);
        // 传话靠名字认人，所以不能重名。
        let second = bots.save(bot("周报"), cx);
        let nova = bots.get(NOVA).unwrap();
        bots.save(
            Bot {
                purpose: "改过".into(),
                ..nova
            },
            cx,
        );
        bots.rename(&first, "月报".into(), cx);
        (first, second)
    });
    let bots = open(&store, cx);
    let mut expected = built_in.clone();
    expected.extend(["月报".into(), "周报 2".into()]);
    assert_eq!(names(&bots, cx), expected);
    bots.update(cx, |bots, cx| {
        assert!(bots.is_changed(NOVA));
        assert_eq!(bots.get(NOVA).unwrap().purpose, "改过");
        // 自带的删不掉，只会恢复原样，位置不变。
        bots.delete(NOVA, cx);
        bots.delete(&first, cx);
        bots.delete(&second, cx);
        assert_ne!(bots.get(NOVA).unwrap().purpose, "改过");
    });
    assert_eq!(names(&open(&store, cx), cx), built_in);
}

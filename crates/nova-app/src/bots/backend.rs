//! 让 bot 来回答聊天。界面只认 [`Backend`]，不知道后面是谁。

use std::rc::Rc;

use nova_bots::{Bot, Cast, Member, ModelChoice, Sites, run};
use nova_core::{Backend, EventStream, Message, tr};
use nova_providers::ProviderConfig;

use super::{SharedBots, SharedMail};
use crate::model::{Models, Provider, SharedModels};

pub struct BotBackend {
    bots: SharedBots,
    mail: SharedMail,
    id: String,
    models: SharedModels,
    /// 没有配置模型时由它来说明原因；演示模式下由它来回答。
    plain: Rc<dyn Backend>,
}

impl BotBackend {
    pub fn new(
        bots: SharedBots,
        mail: SharedMail,
        id: String,
        models: SharedModels,
        plain: Rc<dyn Backend>,
    ) -> Self {
        Self {
            bots,
            mail,
            id,
            models,
            plain,
        }
    }

    fn bot(&self) -> Option<Bot> {
        let bots = self.bots.borrow();
        bots.iter().find(|bot| bot.id == self.id).cloned()
    }
}

/// bot 用哪个模型。指定的那家不能用了，就跟着聊天用的走，回复旁边会写实际用的是谁。
pub fn model_of(bot: &Bot, models: &Models) -> Option<(Provider, ProviderConfig)> {
    chosen(bot.model.as_ref(), models).or_else(|| {
        let config = models.ready.get(&models.active)?;
        Some((models.active, config.clone()))
    })
}

fn chosen(choice: Option<&ModelChoice>, models: &Models) -> Option<(Provider, ProviderConfig)> {
    let choice = choice?;
    let provider = Provider::from_key(&choice.provider)?;
    let config = models.ready.get(&provider)?;
    Some((provider, config.with_model(&choice.model)))
}

/// 写完再查一遍用哪个模型。指定的用不了，就用回答的那个。
fn checker_of(bot: &Bot, models: &Models) -> Option<(ProviderConfig, String)> {
    let found = chosen(bot.checker.as_ref(), models).or_else(|| model_of(bot, models));
    let (provider, config) = found.filter(|_| bot.check)?;
    let name = format!("{} · {}", provider.label(), config.model());
    Some((config, name))
}

impl Backend for BotBackend {
    fn model(&self) -> Option<String> {
        let models = self.models.borrow();
        let bot = self.bot();
        match bot.and_then(|bot| Some((bot.name.clone(), model_of(&bot, &models)?))) {
            // 名字也写上：它会和回复一起存下来，以后改名或删掉了也知道当时是谁答的。
            Some((name, (provider, config))) => {
                let (provider, model) = (provider.label(), config.model());
                Some(format!("{name} · {provider} · {model}"))
            }
            None => self.plain.model(),
        }
    }

    fn title(&self, history: &[Message]) -> Option<EventStream> {
        self.plain.title(history)
    }

    fn start(&self, history: &[Message]) -> EventStream {
        let models = self.models.borrow();
        let bots = self.bots.borrow();
        let known = self
            .bot()
            .is_some_and(|bot| model_of(&bot, &models).is_some());
        if !known {
            return self.plain.start(history);
        }
        let members = bots.iter().map(|bot| Member {
            model: model_of(bot, &models)
                .map(|(_, config)| config)
                .ok_or_else(|| tr("没有可以用的模型", "No model is available").to_string()),
            checker: checker_of(bot, &models),
            bot: bot.clone(),
        });
        let cast = Cast {
            members: members.collect(),
            language: tr("Simplified Chinese", "English").into(),
            now: jiff::ZonedDateTime::now()
                .strftime("%A %Y-%m-%d %H:%M (%Z)")
                .to_string(),
            sites: Sites::default(),
            mail: self.mail.borrow().clone(),
        };
        run(cast, &self.id, history)
    }
}

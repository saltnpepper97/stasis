//! Hears what apps ask of another program that offers
//! `org.freedesktop.ScreenSaver`, and what it answers.

use std::num::NonZeroU32;

use zbus::message::{Flags, Type};
use zbus::{Connection, MatchRule, Message, MessageStream};

use super::bus::{self, BUS, BUS_PATH};
use super::screensaver::{MOST, Request, SERVICE};
use crate::manager::Holder;

pub enum Overheard {
    Added(Request),
    Ended {
        client: String,
        cookie: u32,
    },
    /// Another program answers from now on. Empty if there is none.
    Owner(String),
}

/// A connection that can only listen, as the bus wants it.
pub struct Listener {
    messages: MessageStream,
    asked: Unanswered,
}

#[derive(Default)]
struct Unanswered(Vec<Asked>);

/// Something an app asked, that has no answer yet.
struct Asked {
    client: String,
    serial: NonZeroU32,
    holder: Holder,
}

impl Listener {
    pub async fn start() -> zbus::Result<Self> {
        let bus = Connection::session().await?;
        let messages = MessageStream::from(&bus);
        let call = |member| {
            let rule = MatchRule::builder().msg_type(Type::MethodCall);
            rule.interface(SERVICE).member(member).build()
        };
        let answer = |kind| MatchRule::builder().msg_type(kind).sender(SERVICE).build();
        let rules = [
            call("Inhibit")?,
            call("UnInhibit")?,
            answer(Type::MethodReturn)?,
            answer(Type::Error)?,
            bus::owner_rule(SERVICE)?,
        ];
        let rules: Vec<_> = rules.iter().map(ToString::to_string).collect();
        let monitoring = Some("org.freedesktop.DBus.Monitoring");
        bus.call_method(
            Some(BUS),
            BUS_PATH,
            monitoring,
            "BecomeMonitor",
            &(rules, 0_u32),
        )
        .await?;
        Ok(Self {
            messages,
            asked: Unanswered::default(),
        })
    }

    pub async fn next(&mut self) -> zbus::Result<Overheard> {
        loop {
            let message = bus::next(&mut self.messages).await?;
            if let Some(news) = self.asked.hear(&message) {
                return Ok(news);
            }
        }
    }
}

impl Unanswered {
    fn hear(&mut self, message: &Message) -> Option<Overheard> {
        let header = message.header();
        let sender = header.sender()?.to_string();
        let body = message.body();
        match header.message_type() {
            Type::MethodCall if header.member()? == "Inhibit" => {
                // Without an answer there is no number to end it with.
                if header.primary().flags().contains(Flags::NO_REPLY_EXPECTED) {
                    return None;
                }
                let (name, reason) = body.deserialize::<(String, String)>().ok()?;
                if self.0.len() >= MOST {
                    self.0.remove(0);
                }
                self.0.push(Asked {
                    client: sender,
                    serial: header.primary().serial_num(),
                    holder: Holder::new(&name, &reason),
                });
                None
            }
            Type::MethodCall => Some(Overheard::Ended {
                client: sender,
                cookie: body.deserialize().ok()?,
            }),
            Type::MethodReturn | Type::Error => {
                let (client, serial) = (header.destination()?, header.reply_serial()?);
                let is_it = |asked: &Asked| asked.serial == serial && client == &*asked.client;
                let asked = self.0.remove(self.0.iter().position(is_it)?);
                Some(Overheard::Added(Request {
                    // An error has none.
                    cookie: body.deserialize().ok()?,
                    client: asked.client,
                    holder: asked.holder,
                    answered_by: sender,
                }))
            }
            // The bus also says that this connection lost its own name.
            Type::Signal if header.member()? == "NameOwnerChanged" => {
                bus::new_owner(message).ok().map(Overheard::Owner)
            }
            Type::Signal => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(client: &str, name: &str) -> Message {
        let call = Message::method_call("/org/freedesktop/ScreenSaver", "Inhibit");
        let call = call.sender(client).interface(SERVICE);
        call.build(&(name, "")).unwrap()
    }

    fn answer(call: &Message, client: &str, cookie: u32) -> Message {
        let answer = Message::method_return(&call.header());
        let answer = answer.sender(":1.1").destination(client);
        answer.build(&cookie).unwrap()
    }

    #[test]
    fn answers_belong_to_the_app_and_the_question() {
        let mut asked = Unanswered::default();
        let (film, music) = (ask(":1.5", "film"), ask(":1.6", "music"));
        for call in [&film, &music] {
            assert!(asked.hear(call).is_none());
        }
        // Apps count their messages themselves, so two can use the same number.
        assert!(asked.hear(&answer(&music, ":1.5", 8)).is_none());

        let mut added = |call, client, cookie| match asked.hear(&answer(call, client, cookie)) {
            Some(Overheard::Added(request)) => (request.holder.name, request.cookie),
            _ => (None, 0),
        };
        assert_eq!(added(&music, ":1.6", 7), (Some("music".into()), 7));
        assert_eq!(added(&film, ":1.5", 9), (Some("film".into()), 9));
        assert_eq!(added(&film, ":1.5", 9), (None, 0), "it was answered");
    }

    #[test]
    fn questions_without_an_answer_do_not_pile_up() {
        let mut asked = Unanswered::default();
        for _ in 0..3 * MOST {
            asked.hear(&ask(":1.5", "film"));
        }
        assert_eq!(asked.0.len(), MOST);
    }
}

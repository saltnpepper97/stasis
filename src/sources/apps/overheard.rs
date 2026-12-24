//! Hears what apps ask of another program that offers
//! `org.freedesktop.ScreenSaver`, and what it answers. `dbus-broker` doesn't
//! tell a connection like this when a service stops, so that isn't known here.

use std::num::NonZeroU32;

use zbus::message::{Flags, Type};
use zbus::{Connection, Message, MessageStream};

use super::requests::{Request, SERVICE};
use crate::manager::Holder;
use crate::sources::bus::{self, BUS, BUS_PATH};

pub enum Overheard {
    Added(Request),
    Ended {
        client: String,
        cookie: u32,
        /// The program it told. `dbus-broker` also passes on what others are told.
        told: String,
    },
}

/// Where the service has its requests. Some programs use the short one.
const PATHS: [&str; 2] = ["/org/freedesktop/ScreenSaver", "/ScreenSaver"];

/// A desktop that never answers must not fill the memory.
const MOST_UNANSWERED: usize = 1000;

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
        // Without the interface, as programs may leave it out. In text, as zbus
        // only takes unique names as a destination.
        let rules = [
            format!("type='method_call',destination='{SERVICE}',member='Inhibit'"),
            format!("type='method_call',destination='{SERVICE}',member='UnInhibit'"),
            format!("type='method_return',sender='{SERVICE}'"),
            format!("type='error',sender='{SERVICE}'"),
        ];
        let monitoring = Some("org.freedesktop.DBus.Monitoring");
        bus.call_method(
            Some(BUS),
            BUS_PATH,
            monitoring,
            "BecomeMonitor",
            &(&rules[..], 0_u32),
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
        // The same program can offer other things with the same names.
        let is_ours = match header.interface() {
            Some(name) => name == SERVICE,
            None => header
                .path()
                .is_none_or(|path| PATHS.contains(&path.as_str())),
        };
        if !is_ours {
            return None;
        }
        match header.message_type() {
            Type::MethodCall if header.member()? == "Inhibit" => {
                // Without an answer there is no number to end it with.
                if header.primary().flags().contains(Flags::NO_REPLY_EXPECTED) {
                    return None;
                }
                let (name, reason) = body.deserialize::<(String, String)>().ok()?;
                if self.0.len() >= MOST_UNANSWERED {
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
                told: header.destination()?.to_string(),
            }),
            kind @ (Type::MethodReturn | Type::Error) => {
                let (client, serial) = (header.destination()?, header.reply_serial()?);
                let is_it = |asked: &Asked| asked.serial == serial && client == &*asked.client;
                let asked = self.0.remove(self.0.iter().position(is_it)?);
                if kind == Type::Error {
                    return None;
                }
                Some(Overheard::Added(Request {
                    cookie: body.deserialize().ok()?,
                    client: asked.client,
                    holder: asked.holder,
                    answered_by: sender,
                    number: 0,
                }))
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
    fn other_services_of_the_same_program_do_not_count() {
        let asks = |path: &str, interface: Option<&str>| {
            let mut asked = Unanswered::default();
            let call = Message::method_call(path, "Inhibit").sender(":1.5");
            let call = match interface {
                Some(interface) => call.interface(interface),
                None => call,
            };
            asked.hear(&call.build(&("film", "")).unwrap());
            !asked.0.is_empty()
        };
        assert!(asks("/ScreenSaver", None));
        assert!(asks("/org/freedesktop/ScreenSaver", None));
        assert!(asks("/anywhere", Some(SERVICE)));
        assert!(!asks("/org/freedesktop/PowerManagement/Inhibit", None));
        let other = "org.freedesktop.PowerManagement.Inhibit";
        assert!(!asks("/ScreenSaver", Some(other)));
    }

    #[test]
    fn a_refused_request_counts_for_nothing() {
        let mut asked = Unanswered::default();
        let film = ask(":1.5", "film");
        asked.hear(&film);
        let refused = Message::error(&film.header(), "org.example.No");
        let refused = refused.sender(":1.1").destination(":1.5");
        assert!(asked.hear(&refused.build(&7_u32).unwrap()).is_none());
        assert!(asked.0.is_empty());
    }

    #[test]
    fn questions_without_an_answer_do_not_pile_up() {
        let mut asked = Unanswered::default();
        for _ in 0..3 * MOST_UNANSWERED {
            asked.hear(&ask(":1.5", "film"));
        }
        assert_eq!(asked.0.len(), MOST_UNANSWERED);
    }
}

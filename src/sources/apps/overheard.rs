//! Hears what apps ask of the desktop portal, of a session manager like GNOME's,
//! and of another program that offers `org.freedesktop.ScreenSaver`, and what
//! they answer. `dbus-broker` doesn't
//! tell a connection like this when a service stops, so that isn't known here.

use std::collections::HashMap;
use std::num::NonZeroU32;

use zbus::message::{Flags, Type};
use zbus::{Connection, Message, MessageStream, OwnedObjectPath, OwnedVariant};

use super::requests::{Id, Request, SERVICE};
use crate::manager::{Blocks, Holder};
use crate::sources::bus::{self, BUS, BUS_PATH};

pub enum Overheard {
    Added(Request),
    Ended {
        client: String,
        service: &'static str,
        id: Id,
        /// The program it told. `dbus-broker` also passes on what others are told.
        told: String,
    },
}

/// Where the service has its requests. Some programs use the short one.
const PATHS: [&str; 2] = ["/org/freedesktop/ScreenSaver", "/ScreenSaver"];

pub const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
/// Each request to the portal has a path of its own in here.
const PORTAL_REQUESTS: &str = "/org/freedesktop/portal/desktop/request/";

pub const SESSION: &str = "org.gnome.SessionManager";
const SESSION_PATH: &str = "/org/gnome/SessionManager";

/// What an app can ask the portal or a session manager to hold off, as far as it
/// matters here. Both use the same numbers.
const SUSPEND: u32 = 4;
const IDLE: u32 = 8;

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
    service: &'static str,
    holder: Holder,
    /// The path that the answer will have, if the app chose it. So it can end
    /// the request before the answer.
    path: Option<String>,
    /// Whether the app ended that path already.
    ended: bool,
}

enum Call {
    Asks {
        service: &'static str,
        holder: Holder,
        path: Option<String>,
    },
    Ends(&'static str, Id),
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
            format!("type='method_call',destination='{SESSION}',member='Inhibit'"),
            format!("type='method_call',destination='{SESSION}',member='Uninhibit'"),
            format!("type='method_return',sender='{SESSION}'"),
            format!("type='error',sender='{SESSION}'"),
            format!("type='method_call',path='{PORTAL_PATH}',member='Inhibit'"),
            format!("type='method_call',path_namespace='{PORTAL_PATH}/request',member='Close'"),
            // The portal also answers private things, such as chosen files. This
            // leaves out all but the paths of requests, and answers that start
            // with one of the folders above them.
            format!("type='method_return',sender='{PORTAL}',arg0path='{PORTAL_REQUESTS}'"),
            format!("type='error',sender='{PORTAL}'"),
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
        match header.message_type() {
            Type::MethodCall => match call(message)? {
                // Without an answer the app can't end it.
                Call::Asks { .. }
                    if header.primary().flags().contains(Flags::NO_REPLY_EXPECTED) =>
                {
                    None
                }
                Call::Asks {
                    service,
                    holder,
                    path,
                } => {
                    if self.0.len() >= MOST_UNANSWERED {
                        self.0.remove(0);
                    }
                    self.0.push(Asked {
                        client: sender,
                        serial: header.primary().serial_num(),
                        service,
                        holder,
                        path,
                        ended: false,
                    });
                    None
                }
                Call::Ends(service, id) => {
                    for asked in &mut self.0 {
                        let is_it =
                            matches!((&id, &asked.path), (Id::Path(id), Some(path)) if id == path);
                        asked.ended |= is_it && asked.client == sender;
                    }
                    Some(Overheard::Ended {
                        client: sender,
                        service,
                        id,
                        told: header.destination()?.to_string(),
                    })
                }
            },
            kind @ (Type::MethodReturn | Type::Error) => {
                let (client, serial) = (header.destination()?, header.reply_serial()?);
                let is_it = |asked: &Asked| asked.serial == serial && client == &*asked.client;
                let asked = self.0.remove(self.0.iter().position(is_it)?);
                if kind == Type::Error {
                    return None;
                }
                let body = message.body();
                let id = if asked.service == PORTAL {
                    Id::Path(body.deserialize::<OwnedObjectPath>().ok()?.to_string())
                } else {
                    Id::Number(body.deserialize().ok()?)
                };
                // The portal may have chosen another path, if that one was taken.
                if asked.ended && matches!(&id, Id::Path(id) if asked.path.as_ref() == Some(id)) {
                    return None;
                }
                Some(Overheard::Added(Request {
                    id,
                    service: asked.service,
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

fn blocks(what: u32) -> Option<Blocks> {
    match what {
        _ if what & IDLE != 0 => Some(Blocks::Everything),
        _ if what & SUSPEND != 0 => Some(Blocks::Suspend),
        // Such as logging out.
        _ => None,
    }
}

/// What a call means, if it is about keeping the computer awake.
fn call(message: &Message) -> Option<Call> {
    let (header, body) = (message.header(), message.body());
    let path = header.path()?.as_str();
    // The same program can offer other things with the same names, and callers
    // may leave out the interface.
    let is_for = |interface: &str, is_path: bool| match header.interface() {
        Some(name) => name == interface,
        None => is_path,
    };
    let is_saver = is_for(SERVICE, PATHS.contains(&path));
    let is_session = is_for(SESSION, path == SESSION_PATH);
    match header.member()?.as_str() {
        "Inhibit" if is_saver => {
            let (name, reason): (String, String) = body.deserialize().ok()?;
            let holder = Holder::new(&name, &reason, Blocks::Everything);
            Some(Call::Asks {
                service: SERVICE,
                holder,
                path: None,
            })
        }
        "UnInhibit" if is_saver => Some(Call::Ends(SERVICE, Id::Number(body.deserialize().ok()?))),
        "Inhibit" if is_session => {
            let (name, _window, reason, what): (String, u32, String, u32) =
                body.deserialize().ok()?;
            Some(Call::Asks {
                service: SESSION,
                holder: Holder::new(&name, &reason, blocks(what)?),
                path: None,
            })
        }
        "Uninhibit" if is_session => {
            Some(Call::Ends(SESSION, Id::Number(body.deserialize().ok()?)))
        }
        "Inhibit" if is_for("org.freedesktop.portal.Inhibit", path == PORTAL_PATH) => {
            let (_window, what, options): (String, u32, HashMap<String, OwnedVariant>) =
                body.deserialize().ok()?;
            let blocks = blocks(what)?;
            let text = |name| options.get(name)?.downcast_ref::<&str>().ok();
            // The portal's rule for the path, which apps rely on too.
            let path = text("handle_token").and_then(|token| {
                let client = header.sender()?.trim_start_matches(':').replace('.', "_");
                Some(format!("{PORTAL_REQUESTS}{client}/{token}"))
            });
            Some(Call::Asks {
                service: PORTAL,
                holder: Holder::new("", text("reason").unwrap_or_default(), blocks),
                path,
            })
        }
        "Close"
            if is_for(
                "org.freedesktop.portal.Request",
                path.starts_with(PORTAL_REQUESTS),
            ) =>
        {
            Some(Call::Ends(PORTAL, Id::Path(path.to_owned())))
        }
        _ => None,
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
            Some(Overheard::Added(request)) => (request.holder.name, Some(request.id)),
            _ => (None, None),
        };
        assert_eq!(
            added(&music, ":1.6", 7),
            (Some("music".into()), Some(Id::Number(7)))
        );
        assert_eq!(
            added(&film, ":1.5", 9),
            (Some("film".into()), Some(Id::Number(9)))
        );
        assert_eq!(added(&film, ":1.5", 9), (None, None), "it was answered");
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
    fn the_portal_says_what_a_request_is_for() {
        let blocks = |what: u32| {
            let call = Message::method_call(PORTAL_PATH, "Inhibit")
                .sender(":1.5")
                .interface("org.freedesktop.portal.Inhibit");
            let options = HashMap::from([("reason", zbus::Variant::from("Playing"))]);
            let mut asked = Unanswered::default();
            asked.hear(&call.build(&("", what, options)).unwrap());
            asked
                .0
                .pop()
                .map(|asked| (asked.holder.reason, asked.holder.blocks))
        };
        let reason = || Some("Playing".to_owned());
        assert_eq!(blocks(IDLE), Some((reason(), Blocks::Everything)));
        assert_eq!(blocks(IDLE | SUSPEND), Some((reason(), Blocks::Everything)));
        assert_eq!(blocks(SUSPEND), Some((reason(), Blocks::Suspend)));
        assert_eq!(blocks(IDLE | 1), Some((reason(), Blocks::Everything)));
        // Logging out and switching users.
        assert_eq!(blocks(1 | 2), None);
    }

    #[test]
    fn an_app_can_end_a_portal_request_before_the_answer() {
        let ask = |client: &str| {
            let options = HashMap::from([("handle_token", zbus::Variant::from("film"))]);
            Message::method_call(PORTAL_PATH, "Inhibit")
                .sender(client)
                .interface("org.freedesktop.portal.Inhibit")
                .build(&("", IDLE, options))
                .unwrap()
        };
        let path = "/org/freedesktop/portal/desktop/request/1_5/film";
        let close = |client: &str| {
            Message::method_call(path, "Close")
                .sender(client)
                .destination(PORTAL)
                .interface("org.freedesktop.portal.Request")
                .build(&())
                .unwrap()
        };
        let mut asked = Unanswered::default();
        let film = ask(":1.5");
        asked.hear(&film);
        asked.hear(&close(":1.6"));
        let added = |asked: &mut Unanswered, film: &Message, path: &str| {
            let answer = Message::method_return(&film.header());
            let answer = answer.sender(":1.1").destination(":1.5");
            let path = OwnedObjectPath::try_from(path).unwrap();
            asked.hear(&answer.build(&path).unwrap()).is_some()
        };
        assert!(added(&mut asked, &film, path), "someone else closed it");

        asked.hear(&film);
        asked.hear(&close(":1.5"));
        assert!(!added(&mut asked, &film, path));

        // It closed an older request, and the portal chose another path.
        asked.hear(&film);
        asked.hear(&close(":1.5"));
        assert!(added(&mut asked, &film, &format!("{path}2")));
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

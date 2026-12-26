//! The list of what apps ask for, and what Stasis answers them.

use zbus::message::{Flags, Type};
use zbus::{Connection, Message};

use crate::manager::{Blocks, Holder};
use crate::sources::bus::BUS;

pub const SERVICE: &str = "org.freedesktop.ScreenSaver";

/// A broken app must not fill the memory. What a desktop took on has no limit,
/// as Stasis would forget something that still counts.
pub const MOST: usize = 100;

/// What an app ends its request with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Id {
    Number(u32),
    Path(String),
}

pub struct Request {
    pub id: Id,
    /// What the app asked it from.
    pub service: &'static str,
    /// Its name on the bus, which it has as long as it is connected.
    pub client: String,
    pub holder: Holder,
    /// The bus name of the program that gave the id.
    pub answered_by: String,
    /// Counts up with every request that another program answered.
    pub number: u64,
}

pub struct Requests {
    pub list: Vec<Request>,
    /// The bus name of Stasis.
    me: String,
    last_cookie: u32,
    /// Whether apps that ask reach Stasis, and not another program.
    is_ours: bool,
    /// The number of the last request that another program answered.
    pub last_number: u64,
}

impl Requests {
    pub fn new(me: String) -> Self {
        Self {
            list: Vec::new(),
            me,
            last_cookie: 0,
            is_ours: false,
            last_number: 0,
        }
    }

    /// Returns whether the list changed.
    pub async fn hear(&mut self, bus: &Connection, message: &Message) -> zbus::Result<bool> {
        let header = message.header();
        match header.message_type() {
            Type::MethodCall => match self.answer(message) {
                Ok(Answer::Added(cookie)) => bus.reply(&header, &cookie).await.map(|()| true),
                Ok(Answer::Ended) => bus.reply(&header, &()).await.map(|()| true),
                Err((error, text)) => {
                    let error = format!("org.freedesktop.DBus.Error.{error}");
                    bus.reply_error(&header, error, &text).await.map(|()| false)
                }
            },
            // Only the bus itself can say who has the name.
            Type::Signal if header.sender().is_some_and(|sender| sender == BUS) => {
                let name = message.body().deserialize::<String>();
                if name.is_ok_and(|name| name == SERVICE) {
                    self.is_ours = header
                        .member()
                        .is_some_and(|member| member == "NameAcquired");
                }
                // The apps have to ask the new one now.
                let me = self.me.clone();
                Ok(!self.is_ours && self.end(|request| request.answered_by == me))
            }
            _ => Ok(false),
        }
    }

    /// Adds what another program answered. Returns whether the list changed, as
    /// what Stasis itself answered is known already.
    pub fn add(&mut self, mut request: Request) -> bool {
        let is_new = request.answered_by != self.me;
        if is_new {
            self.last_number += 1;
            request.number = self.last_number;
            self.list.push(request);
        }
        is_new
    }

    /// An app told another program that it is done.
    /// One program can offer several services, each with numbers of its own.
    pub fn end_elsewhere(&mut self, client: &str, service: &str, id: &Id, told: &str) -> bool {
        let me = self.me.clone();
        self.end(|request| {
            request.answered_by != me
                && request.service == service
                && (told == request.service || told == request.answered_by)
                && request.client == client
                && request.id == *id
        })
    }

    /// Ends what programs answered that no longer have this service, up to the
    /// request with this number. Nobody has it if `owner` is empty. Stasis hears
    /// first-hand when it loses the service itself.
    pub fn answered_only_by(&mut self, service: &str, owner: &str, number: u64) -> bool {
        let me = self.me.clone();
        self.end(|request| {
            request.answered_by != me
                && request.service == service
                && request.answered_by != owner
                && request.number <= number
        })
    }

    /// Fills in the name of an app that didn't give one.
    pub fn name(&mut self, client: &str, name: &str) -> bool {
        let mut found = false;
        for request in &mut self.list {
            if request.client == client && request.holder.name.is_none() {
                request.holder.name = Holder::new(name, "", Blocks::default()).name;
                found = true;
            }
        }
        found
    }

    fn answer(&mut self, call: &Message) -> Result<Answer, (&'static str, &'static str)> {
        let header = call.header();
        let unknown = ("UnknownMethod", "Stasis only offers Inhibit and UnInhibit");
        let (Some(client), Some(member)) = (header.sender(), header.member()) else {
            return Err(unknown);
        };
        if header.interface().is_some_and(|name| name != SERVICE) {
            return Err(unknown);
        }
        let client = client.as_str();
        match member.as_str() {
            "Inhibit" => {
                let Ok((name, reason)) = call.body().deserialize::<(String, String)>() else {
                    return Err(("InvalidArgs", "Inhibit needs a name and a reason"));
                };
                if !self.is_ours {
                    return Err(("Failed", "another program answers this now"));
                }
                // Without the number, the app could never end it.
                if header.primary().flags().contains(Flags::NO_REPLY_EXPECTED) {
                    return Err((
                        "InvalidArgs",
                        "Inhibit needs a caller that waits for the number",
                    ));
                }
                let ours = self.list.iter().filter(|r| r.answered_by == self.me);
                if ours.count() >= MOST {
                    return Err(("LimitsExceeded", "too many requests"));
                }
                self.last_cookie = self.last_cookie.checked_add(1).unwrap_or(1);
                self.list.push(Request {
                    id: Id::Number(self.last_cookie),
                    service: SERVICE,
                    client: client.to_owned(),
                    holder: Holder::new(&name, &reason, Blocks::Everything),
                    answered_by: self.me.clone(),
                    number: 0,
                });
                Ok(Answer::Added(self.last_cookie))
            }
            "UnInhibit" => {
                let Ok(cookie) = call.body().deserialize::<u32>() else {
                    return Err(("InvalidArgs", "UnInhibit needs the number from Inhibit"));
                };
                let me = self.me.clone();
                if self.end(|request| {
                    request.answered_by == me
                        && request.id == Id::Number(cookie)
                        && request.client == client
                }) {
                    Ok(Answer::Ended)
                } else {
                    Err(("InvalidArgs", "you have no request with this number"))
                }
            }
            _ => Err(unknown),
        }
    }

    /// Returns whether there was such a request.
    pub fn end(&mut self, which: impl Fn(&Request) -> bool) -> bool {
        let before = self.list.len();
        self.list.retain(|request| !which(request));
        self.list.len() < before
    }
}

enum Answer {
    Added(u32),
    Ended,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same app asked Stasis and a desktop, and got the same number.
    fn requests() -> Requests {
        let request = |answered_by: &str| Request {
            id: Id::Number(1),
            service: SERVICE,
            client: ":1.5".into(),
            holder: Holder::default(),
            answered_by: answered_by.into(),
            number: 0,
        };
        Requests {
            list: vec![request("me"), request("desktop")],
            me: "me".into(),
            last_cookie: 1,
            is_ours: true,
            last_number: 0,
        }
    }

    #[test]
    fn a_new_owner_ends_only_what_others_answered() {
        let mut requests = requests();
        assert!(!requests.answered_only_by(SERVICE, "desktop", 0));
        assert!(requests.answered_only_by(SERVICE, "", 0));
        assert_eq!(requests.list.len(), 1);
        assert_eq!(requests.list[0].answered_by, "me");
    }

    #[test]
    fn old_news_of_an_owner_ends_nothing_new() {
        let mut requests = requests();
        let mut newer = requests.list.remove(1);
        newer.answered_by = "newer".into();
        assert!(requests.add(newer));
        // This was asked before the newer desktop answered anything.
        assert!(!requests.answered_only_by(SERVICE, "desktop", 0));
        assert!(!requests.answered_only_by(SERVICE, "newer", 1));
        assert!(requests.answered_only_by(SERVICE, "desktop", 1));
    }

    #[test]
    fn an_app_ends_only_its_own_where_it_asked() {
        let mut requests = requests();
        assert!(!requests.end_elsewhere(":1.5", SERVICE, &Id::Number(1), ":1.9"));
        assert!(!requests.end_elsewhere(":1.6", SERVICE, &Id::Number(1), SERVICE));
        assert!(!requests.end_elsewhere(":1.5", SERVICE, &Id::Number(2), SERVICE));
        assert!(requests.end_elsewhere(":1.5", SERVICE, &Id::Number(1), "desktop"));
        assert!(!requests.end_elsewhere(":1.5", SERVICE, &Id::Number(1), SERVICE));
        assert_eq!(requests.list[0].answered_by, "me");
    }

    #[test]
    fn the_portal_and_the_screensaver_have_nothing_to_do_with_each_other() {
        let mut requests = requests();
        requests.list[1].service = "portal";
        assert!(!requests.end_elsewhere(":1.5", SERVICE, &Id::Number(1), SERVICE));
        // Even if the same program offers both.
        assert!(!requests.end_elsewhere(":1.5", SERVICE, &Id::Number(1), "desktop"));
        assert!(!requests.answered_only_by(SERVICE, "", 1));
        assert!(requests.answered_only_by("portal", "", 1));
    }

    #[test]
    fn only_apps_without_a_name_get_one() {
        let mut requests = requests();
        requests.list[0].holder.name = Some("mpv".into());
        assert!(!requests.name(":1.9", "other"));
        assert!(requests.name(":1.5", "firefox"));
        assert!(!requests.name(":1.5", "again"));
        let names = requests.list.iter().map(|request| &request.holder.name);
        let expected = [Some("mpv".to_owned()), Some("firefox".to_owned())];
        assert!(names.eq(&expected));
    }

    #[test]
    fn what_a_desktop_took_on_leaves_room_for_stasis() {
        let mut requests = requests();
        for number in 0..MOST as u32 {
            let request = Request {
                id: Id::Number(number),
                service: "portal",
                client: ":1.7".into(),
                holder: Holder::default(),
                answered_by: "desktop".into(),
                number: 0,
            };
            requests.add(request);
        }
        let call = Message::method_call("/ScreenSaver", "Inhibit").sender(":1.5");
        let call = call.build(&("mpv", "")).unwrap();
        assert!(matches!(requests.answer(&call), Ok(Answer::Added(2))));
    }
}

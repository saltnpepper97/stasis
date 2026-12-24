//! Matches names such as `steam_app_*`.

/// Whether a name fits a pattern. `*` stands for any text, also none, and `?`
/// for one character. Upper and lower case are the same, as apps aren't
/// consistent about it.
pub fn matches(pattern: &str, name: &str) -> bool {
    let lower = |text: &str| {
        text.chars()
            .flat_map(char::to_lowercase)
            .collect::<Vec<_>>()
    };
    let (pattern, name) = (lower(pattern), lower(name));
    let (mut p, mut n) = (0, 0);
    // The last `*`, and how much of the name it stood for so far.
    let mut star = None;
    while n < name.len() {
        if pattern.get(p) == Some(&'*') {
            star = Some((p, n));
            p += 1;
        } else if pattern.get(p).is_some_and(|c| *c == '?' || *c == name[n]) {
            p += 1;
            n += 1;
        } else if let Some((place, end)) = star {
            star = Some((place, end + 1));
            p = place + 1;
            n = end + 1;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// Whether one of these names fits one of the patterns.
pub fn any(patterns: &[String], names: &[impl AsRef<str>]) -> bool {
    let fits = |pattern| names.iter().any(|name| matches(pattern, name.as_ref()));
    patterns.iter().any(|pattern| fits(pattern))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_has_to_fit_the_whole_name() {
        for (pattern, name, fits) in [
            ("mpv", "mpv", true),
            ("mpv", "MPV", true),
            ("mpv", "mpvs", false),
            ("mpv", "", false),
            ("steam_app_*", "steam_app_1145360", true),
            ("steam_app_*", "steam_app_", true),
            ("steam_app_*", "steam", false),
            ("*handbrake*", "fr.handbrake.ghb", true),
            ("*a*b", "aXbXab", true),
            ("*a*b", "aXbXa", false),
            ("org.?.app", "org.x.app", true),
            ("org.?.app", "org.xy.app", false),
            ("org.?.app", "orgxxxapp", false),
            ("?", "ä", true),
            ("*", "anything", true),
            ("**", "", true),
            ("?", "", false),
        ] {
            assert_eq!(matches(pattern, name), fits, "{pattern} and {name}");
        }
    }

    #[test]
    fn many_stars_take_no_time() {
        let (pattern, name) = ("*a".repeat(500), "a".repeat(5000) + "b");
        assert!(!matches(&pattern, &name));
    }
}

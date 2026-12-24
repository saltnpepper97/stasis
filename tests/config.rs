use std::time::Duration;

use stasis::config::{self, Config, Mode, Power, StepConfig};
use stasis::step::StepName;

fn load(name: &str, text: &str) -> Result<Config, String> {
    let path = format!("{}/{name}.kugi", env!("CARGO_TARGET_TMPDIR"));
    std::fs::write(&path, format!(":: version 1\n{text}")).unwrap();
    config::load(&path).map_err(|error| error.to_string())
}

fn with_profile(name: &str) -> Mode {
    Mode {
        profile: Some(name.into()),
        ..Mode::default()
    }
}

fn on_battery(profile: Option<&str>) -> Mode {
    Mode {
        profile: profile.map(Into::into),
        power: Some(Power::Battery),
    }
}

#[test]
fn steps_are_read_in_file_order() {
    let config = load(
        "order",
        r#"
suspend { at 30m, run "zzz" }
step "dim" { at 4m, run "dim", resume "undim" }
lock { at 5m, run "hyprlock" }
"#,
    )
    .unwrap();

    let step = |name, minutes: u64, run: &str, resume: Option<&str>| StepConfig {
        name,
        at: Duration::from_secs(minutes * 60),
        run: Some(run.into()),
        resume: resume.map(Into::into),
        enabled: true,
        warn: None,
    };
    assert_eq!(
        config.settings(&Mode::default()).steps,
        [
            step(StepName::Suspend, 30, "zzz", None),
            step(StepName::Custom("dim".into()), 4, "dim", Some("undim")),
            step(StepName::Lock, 5, "hyprlock", None),
        ]
    );
}

#[test]
fn a_built_in_step_keeps_its_place_between_named_ones() {
    let config = load(
        "between",
        r#"
step "a" { at 5m, run "a" }
suspend { at 5m, run "zzz" }
step "b" { at 5m, run "b" }
"#,
    )
    .unwrap();

    let names: Vec<_> = config
        .settings(&Mode::default())
        .steps
        .iter()
        .map(|s| s.name.to_string())
        .collect();
    assert_eq!(names, ["step \"a\"", "suspend", "step \"b\""]);
}

#[test]
fn mistakes_name_the_setting_and_the_line() {
    for (name, text, expected) in [
        ("typo", "lock { at 5m, rum \"x\" }", "rum"),
        ("no-run", "lock { at 5m }", "run"),
        (
            "no-run-screen",
            r#"screen-off { at 5m, resume "true" }"#,
            "run",
        ),
        ("no-run-step", "step \"dim\" { at 5m }", "run"),
        ("quoted-time", "lock { at \"5m\", run \"x\" }", "lock.at"),
        ("zero", "lock { at 0s, run \"x\" }", "more than zero"),
    ] {
        let error = load(name, text).unwrap_err();
        assert!(error.contains(expected), "{error}");
        assert!(error.contains(&format!("{name}.kugi:2")), "{error}");
    }
}

#[test]
fn screen_off_works_without_commands() {
    let config = load("screens", "screen-off { at 5m }").unwrap();
    let step = &config.settings(&Mode::default()).steps[0];
    assert_eq!(step.name, StepName::ScreenOff);
    assert_eq!((&step.run, &step.resume), (&None, &None));
}

#[test]
fn suspend_works_without_a_command() {
    let config = load("no-run-suspend", "suspend { at 30m }").unwrap();
    assert_eq!(config.settings(&Mode::default()).steps[0].run, None);
}

/// Also with every part on that is switched off, or those would go stale.
#[test]
fn apps_can_hold_off_everything_or_only_suspend() {
    let text = r#"
keep-awake { apps ["mpv", "steam_app_*"] }
no-suspend { apps ["*handbrake*"] }
on-battery { no-suspend { apps [] } }
profile "tv" { keep-awake { apps ["kodi"] } }
profile "own" { inherit false }
"#;
    let config = load("apps", text).unwrap();
    let apps = |mode: &Mode| {
        let settings = config.settings(mode);
        assert!(settings.keep_awake.inhibitors, "nothing changed that");
        [&settings.keep_awake.apps, &settings.no_suspend.apps].map(|apps| apps.join(" "))
    };
    assert_eq!(apps(&Mode::default()), ["mpv steam_app_*", "*handbrake*"]);
    assert_eq!(apps(&on_battery(None)), ["mpv steam_app_*", ""]);
    // A list in a profile takes the place of the main one.
    assert_eq!(apps(&with_profile("tv")), ["kodi", "*handbrake*"]);
    assert_eq!(apps(&with_profile("own")), ["", ""]);

    for text in [
        r#"keep-awake { apps [""] }"#,
        r#"no-suspend { apps ["mpv", " "] }"#,
    ] {
        let error = load("empty-app", text).unwrap_err().to_string();
        assert!(error.contains("a name can't be empty"), "{error}");
    }
}

#[test]
fn what_plays_can_hold_off_everything_only_suspend_or_nothing() {
    let text = r#"
no-suspend { media ["spotify"] }
ignore { media ["cava"], remote-media false }
profile "work" { keep-awake { media false }, ignore { media [] } }
"#;
    let config = load("media", text).unwrap();
    let main = config.settings(&Mode::default());
    assert!(main.keep_awake.media);
    assert_eq!(main.no_suspend.media, ["spotify"]);
    assert_eq!(main.ignore.media, ["cava"]);
    let work = config.settings(&with_profile("work"));
    assert!(!work.keep_awake.media && work.ignore.media.is_empty());
    assert!(!work.ignore.remote_media, "the profile doesn't mention it");
    assert!(
        load("usual", "")
            .unwrap()
            .settings(&Mode::default())
            .ignore
            .remote_media
    );
}

#[test]
fn the_example_loads() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/stasis.kugi");
    let example = std::fs::read_to_string(path).unwrap();
    let all = example.replace("! ", "").replace(":: version 1\n", "");
    assert_ne!(all, example);
    let (as_it_is, all) = (config::load(path).unwrap(), load("all", &all).unwrap());
    let nothing: [String; 0] = [];
    assert_eq!(
        (&as_it_is.warnings[..], &all.warnings[..]),
        (&nothing[..], &nothing[..])
    );

    let order = |config: &Config, mode: &Mode| config.settings(mode).order();
    let usual = Mode::default();
    assert_eq!(
        order(&as_it_is, &usual),
        "dim at 4m → lock at 5m → suspend at 30m"
    );
    let with_screen = "dim at 4m → lock at 5m → screen-off at 6m → suspend at 30m";
    assert_eq!(order(&all, &usual), with_screen);
    let battery = "dim at 1m → lock at 2m → screen-off at 6m → suspend at 10m";
    assert_eq!(order(&all, &on_battery(None)), battery);
    assert_eq!(order(&as_it_is, &with_profile("presenting")), "none");
    assert_eq!(
        order(&as_it_is, &with_profile("night")),
        "lock at 2m → suspend at 5m"
    );
    assert!(all.settings(&usual).sleep.before.is_some());
    assert!(as_it_is.settings(&usual).notifications.resume);
    assert!(!all.settings(&usual).notifications.resume);
}

#[test]
fn the_screen_locks_before_sleep_unless_told_otherwise() {
    let config = |name, text| load(name, text).unwrap();

    let usual = config("sleep-usual", "");
    let usual = &usual.settings(&Mode::default()).sleep;
    assert!(usual.lock_first);
    assert_eq!((&usual.before, &usual.after), (&None, &None));

    let set = config(
        "sleep-set",
        r#"sleep { lock-first false, before "a", after "b" }"#,
    );
    let set = &set.settings(&Mode::default()).sleep;
    assert!(!set.lock_first);
    assert_eq!(
        (&set.before, &set.after),
        (&Some("a".into()), &Some("b".into()))
    );
}

#[test]
fn steps_are_shown_in_the_order_they_run() {
    let config = load(
        "shown",
        r#"
suspend { at 1h30m }
screen-off { at 5m, run "a" }
step "dim" { at 90s, run "b" }
lock { at 5m, run "c" }
"#,
    )
    .unwrap();
    assert_eq!(
        config.settings(&Mode::default()).order(),
        "dim at 1m 30s → screen-off at 5m → lock at 5m → suspend at 1h 30m"
    );
    assert_eq!(
        load("shown-none", "")
            .unwrap()
            .settings(&Mode::default())
            .order(),
        "none"
    );
}

#[test]
fn a_problem_in_switched_off_config_is_a_warning() {
    let text = "! lock { at 5m, at 6m, run \"x\" }\nsuspend { at 5m }";
    let config = load("off", text).unwrap();
    assert_eq!(config.settings(&Mode::default()).steps.len(), 1);
    assert_eq!(config.warnings.len(), 1);
    assert!(
        config.warnings[0].contains("off.kugi:2"),
        "{:?}",
        config.warnings
    );
}

#[test]
fn names_of_built_in_steps_are_reserved() {
    for name in ["lock", "screen-off", "suspend"] {
        let text =
            format!("step \"dim\" {{ at 4m, run \"x\" }}\nstep \"{name}\" {{ at 5m, run \"x\" }}");
        let error = load(&format!("reserved-{name}"), &text).unwrap_err();
        assert!(error.contains(&format!("write {name} {{ … }}")), "{error}");
        assert!(
            error.contains(&format!("reserved-{name}.kugi:3")),
            "{error}"
        );
    }
    // Only exactly these.
    for name in ["lock-a", "lock-b", "Lock", "my lock", "suspend2"] {
        let text = format!("step \"{name}\" {{ at 5m, run \"x\" }}");
        let config = load("free", &text).unwrap();
        assert_eq!(
            config.settings(&Mode::default()).steps[0].name,
            StepName::Custom(name.into())
        );
    }
}

#[test]
fn check_reads_the_file_it_is_given() {
    let check = |name: &str, text: &str| {
        let _ = load(name, text);
        let path = format!("{}/{name}.kugi", env!("CARGO_TARGET_TMPDIR"));
        stasis::cli::check(Some(&path))
    };
    let good = check("check-good", "suspend { at 7m }").unwrap();
    assert!(good.contains("No mistakes found"), "{good}");
    assert!(good.contains("Steps: suspend at 7m"), "{good}");

    let odd = check("check-odd", "! suspend { at 5m, at 6m }").unwrap();
    assert!(odd.contains("defined twice"), "{odd}");
    assert!(!odd.contains("No mistakes"), "{odd}");

    let bad = check("check-bad", "lok { at 5m }").unwrap_err();
    assert!(bad.contains("lok"), "{bad}");
}

#[test]
fn a_step_can_be_turned_off() {
    let text = "lock { at 5m, run \"x\", enabled false }\nsuspend { at 6m, enabled true }";
    let config = load("enabled", text).unwrap();
    let enabled: Vec<_> = config
        .settings(&Mode::default())
        .steps
        .iter()
        .map(|step| step.enabled)
        .collect();
    assert_eq!(enabled, [false, true]);
    assert_eq!(config.settings(&Mode::default()).order(), "suspend at 6m");
}

const MAIN: &str = r#"
step "dim" { at 4m, run "dim", resume "undim" }
lock { at 5m, run "hyprlock" }
suspend { at 30m }
sleep { before "a", after "b" }
"#;

#[test]
fn a_profile_changes_only_what_it_mentions() {
    let profile = r#"
profile "tv" {
  lock { enabled false }
  step "dim" { at 10m }
  step "music" { at 6m, run "stop" }
  sleep { before "c" }
}
"#;
    let config = load("profile", &format!("{MAIN}{profile}")).unwrap();
    assert_eq!(config.profiles().collect::<Vec<_>>(), ["tv"]);
    let main = load("profile-main", MAIN).unwrap();
    assert_eq!(
        config.settings(&Mode::default()),
        main.settings(&Mode::default())
    );
    assert_eq!(
        config.settings(&with_profile("gone")),
        main.settings(&Mode::default())
    );

    let tv = config.settings(&with_profile("tv"));
    assert_eq!(
        tv.order(),
        "music at 6m → dim at 10m → suspend at 30m",
        "the lock is off"
    );
    let dim = &tv.steps[0];
    assert_eq!(
        (dim.run.as_deref(), dim.resume.as_deref()),
        (Some("dim"), Some("undim"))
    );
    assert_eq!(tv.steps[1].run.as_deref(), Some("hyprlock"));
    assert!(tv.sleep.lock_first);
    assert_eq!(tv.sleep.before.as_deref(), Some("c"));
    assert_eq!(tv.sleep.after.as_deref(), Some("b"));
}

#[test]
fn a_profile_can_start_from_nothing() {
    let profile = "profile \"bare\" { inherit false, suspend { at 1h } }";
    let config = load("bare", &format!("{MAIN}{profile}")).unwrap();
    let bare = config.settings(&with_profile("bare"));
    assert_eq!(bare.steps.len(), 1);
    assert_eq!(bare.order(), "suspend at 1h");
    assert_eq!((&bare.sleep.before, &bare.sleep.after), (&None, &None));
}

#[test]
fn mistakes_in_a_profile_show_on_loading() {
    for (name, text, expected) in [
        ("p-typo", "profile \"a\" { lok { at 5m } }", "lok"),
        (
            "p-new",
            "profile \"a\" { lock { at 5m } }",
            "lock needs run",
        ),
        (
            "p-bare",
            "profile \"a\" { inherit false, lock { run \"x\" } }",
            "lock needs at",
        ),
        ("p-none", "profile \"none\" { }", "can't be called"),
        ("p-in-p", "profile \"a\" { profile \"b\" { } }", "inside"),
        ("p-inherit", "inherit false", "only works in a profile"),
        (
            "p-reserved",
            "profile \"a\" { step \"lock\" { at 5m } }",
            "reserved",
        ),
    ] {
        let error = load(name, text).unwrap_err();
        assert!(error.contains(expected), "{error}");
        assert!(error.contains(&format!("{name}.kugi:2")), "{error}");
    }
}

/// Loads a config that includes others, each with its name and text.
fn load_with(name: &str, files: &[(&str, &str)], text: &str) -> Config {
    for (file, text) in files {
        load(&format!("{name}-{file}"), text).unwrap();
    }
    let include = |line: &str| match line.strip_prefix("include ") {
        Some(file) => format!(":: include \"{name}-{file}.kugi\""),
        None => line.into(),
    };
    let lines: Vec<_> = text.lines().map(include).collect();
    load(name, &lines.join("\n")).unwrap()
}

fn names(settings: &config::Settings) -> Vec<&str> {
    settings
        .steps
        .iter()
        .map(|step| step.name.as_str())
        .collect()
}

#[test]
fn steps_from_other_files_keep_the_order_of_the_includes() {
    // The padding makes places in different files useless to compare.
    let files = [
        ("a", "\n\n\n\n\nstep \"a\" { at 5m, run \"x\" }"),
        ("b", "\n\n\nstep \"b\" { at 5m, run \"x\" }"),
        ("c", "step \"c\" { at 5m, run \"x\" }"),
    ];
    let lock = "lock { at 5m, run \"x\" }";
    let text = format!("include a\ninclude b\ninclude c\n{lock}");
    let config = load_with("includes", &files, &text);
    assert_eq!(
        names(config.settings(&Mode::default())),
        ["a", "b", "c", "lock"]
    );

    let text = format!("step \"m\" {{ at 5m, run \"x\" }}\n{lock}\ninclude a");
    let config = load_with("include-last", &files, &text);
    assert_eq!(names(config.settings(&Mode::default())), ["m", "lock", "a"]);

    let text = "step \"m\" { at 5m, run \"x\" }\ninclude b\nstep \"n\" { at 5m, run \"x\" }";
    let config = load_with("include-between", &files, text);
    assert_eq!(names(config.settings(&Mode::default())), ["m", "b", "n"]);
}

#[test]
fn steps_of_a_profile_keep_the_order_of_the_includes() {
    let step = |name: &str| format!("profile \"p\" {{ step \"{name}\" {{ at 5m, run \"x\" }} }}");
    let (first, second) = (format!("\n\n\n{}", step("first")), step("second"));
    let files = [("a", first.as_str()), ("b", second.as_str())];
    let config = load_with("profile-includes", &files, "include a\ninclude b");
    assert_eq!(
        names(config.settings(&with_profile("p"))),
        ["first", "second"]
    );
}

#[test]
fn a_profile_wins_over_every_main_setting_and_nothing_else() {
    let text = r#"
lock { at 5m, run "a", resume "b", enabled false }
sleep { lock-first false, before "c", after "d" }
profile "all" {
  lock { at 6m, run "e", resume "f", enabled true }
  sleep { lock-first true, before "g", after "h" }
}
profile "nothing" { }
"#;
    let config = load("wins", text).unwrap();
    let all = config.settings(&with_profile("all"));
    let lock = StepConfig {
        name: StepName::Lock,
        at: Duration::from_secs(360),
        run: Some("e".into()),
        resume: Some("f".into()),
        enabled: true,
        warn: None,
    };
    assert_eq!(all.steps, [lock]);
    assert!(all.sleep.lock_first);
    assert_eq!(all.sleep.before.as_deref(), Some("g"));
    assert_eq!(all.sleep.after.as_deref(), Some("h"));

    let main = config.settings(&Mode::default());
    assert!(!main.sleep.lock_first && !main.steps[0].enabled);
    assert_eq!(config.settings(&with_profile("nothing")), main);
}

#[test]
fn a_check_shows_every_profile() {
    let text = "suspend { at 5m }\nprofile \"tv\" { suspend { at 9m } }";
    load("check-profile", text).unwrap();
    let path = format!("{}/check-profile.kugi", env!("CARGO_TARGET_TMPDIR"));
    let shown = stasis::cli::check(Some(&path)).unwrap();
    assert!(
        shown.contains("Profile tv\nSteps: suspend at 9m"),
        "{shown}"
    );
}

#[test]
fn a_missing_name_is_a_mistake() {
    for (name, text, expected) in [
        ("no-name", "profile { tv { } }", "profile needs a name"),
        (
            "no-name-step",
            "step { dim { at 5m, run \"x\" } }",
            "step needs a name",
        ),
        ("empty-name", "profile \"\" { }", "profile needs a name"),
        (
            "in-profile",
            "profile \"a\" { step { dim { at 5m } } }",
            "step needs a name",
        ),
    ] {
        let error = load(name, text).unwrap_err();
        assert!(error.contains(expected), "{error}");
        assert!(error.contains(&format!("{name}.kugi:2")), "{error}");
    }
}

const BATTERY: &str = r#"
on-battery {
  step "dim" { at 1m }
  lock { at 2m }
  sleep { before "low" }
}
profile "tv" { lock { at 9m } }
profile "bare" { inherit false, suspend { at 1h } }
"#;

#[test]
fn a_battery_changes_only_what_it_mentions_and_a_profile_wins() {
    let config = load("battery", &format!("{MAIN}{BATTERY}")).unwrap();
    let order = |mode: &Mode| config.settings(mode).order();
    let ac = Mode {
        power: Some(Power::Ac),
        ..Mode::default()
    };
    assert_eq!(order(&ac), "dim at 4m → lock at 5m → suspend at 30m");
    assert_eq!(order(&Mode::default()), order(&ac), "without UPower");
    let battery = config.settings(&on_battery(None));
    assert_eq!(battery.order(), "dim at 1m → lock at 2m → suspend at 30m");
    assert_eq!(battery.sleep.before.as_deref(), Some("low"));
    assert_eq!(battery.sleep.after.as_deref(), Some("b"));

    assert_eq!(
        order(&with_profile("tv")),
        "dim at 4m → lock at 9m → suspend at 30m"
    );
    let tv = order(&on_battery(Some("tv")));
    assert_eq!(tv, "dim at 1m → lock at 9m → suspend at 30m");
    // It starts from nothing, so the battery changes nothing.
    let bare = config.settings(&on_battery(Some("bare")));
    assert_eq!(bare, config.settings(&with_profile("bare")));
    assert_eq!(bare.order(), "suspend at 1h");
}

#[test]
fn a_check_shows_what_a_battery_changes() {
    load("check-battery", &format!("{MAIN}{BATTERY}")).unwrap();
    let path = format!("{}/check-battery.kugi", env!("CARGO_TARGET_TMPDIR"));
    let shown = stasis::cli::check(Some(&path)).unwrap();
    assert!(
        shown.contains("\n\nOn battery\nSteps: dim at 1m"),
        "{shown}"
    );
    assert!(shown.contains("\n\nProfile tv on battery\n"), "{shown}");
    assert!(!shown.contains("bare on battery"), "{shown}");

    let command = "on-battery { lock { run \"other\" } }";
    load("check-battery", &format!("{MAIN}{command}")).unwrap();
    let shown = stasis::cli::check(Some(&path)).unwrap();
    assert!(
        shown.ends_with("On battery\nThe same times, but other settings"),
        "{shown}"
    );
}

#[test]
fn mistakes_on_battery_show_on_loading() {
    for (name, text, expected) in [
        ("b-new", "on-battery { lock { at 5m } }", "lock needs run"),
        (
            "b-inherit",
            "on-battery { inherit false }",
            "only works in a profile",
        ),
        (
            "b-profile",
            "on-battery { profile \"a\" { } }",
            "inside on-battery",
        ),
        ("b-twice", "on-battery { on-battery { } }", "inside itself"),
        (
            "b-in-p",
            "profile \"a\" { on-battery { } }",
            "inside a profile",
        ),
    ] {
        let error = load(name, text).unwrap_err();
        assert!(error.contains(expected), "{error}");
        assert!(error.contains(&format!("{name}.kugi:2")), "{error}");
    }
}

#[test]
fn a_warning_is_read_and_changed_setting_by_setting() {
    let text = r#"
lock { at 5m, run "x", warn { before 10s, message "soon" } }
profile "tv" { lock { warn { before 20s, icon "tv" } } }
"#;
    let config = load("warn", text).unwrap();
    let warn = |mode: &Mode| {
        let warn = config.settings(mode).steps[0].warn.as_ref().unwrap();
        (warn.before.as_secs(), &*warn.message, warn.icon.as_deref())
    };
    assert_eq!(warn(&Mode::default()), (10, "soon", None));
    assert_eq!(warn(&with_profile("tv")), (20, "soon", Some("tv")));

    for (name, warn, expected) in [
        ("w-before", "message \"soon\"", "lock needs before in warn"),
        ("w-message", "before 10s", "lock needs message in warn"),
        ("w-long", "before 5m, message \"soon\"", "come too early"),
        ("w-typo", "before 10s, mesage \"soon\"", "mesage"),
    ] {
        let text = format!("lock {{ at 5m, run \"x\", warn {{ {warn} }} }}");
        let error = load(name, &text).unwrap_err();
        assert!(error.contains(expected), "{error}");
        assert!(error.contains(&format!("{name}.kugi:2")), "{error}");
    }
}

#[test]
fn a_mistake_is_blamed_on_the_layer_that_made_it() {
    let main = "lock { at 5m, run \"x\", warn { before 10s, message \"m\" } }";
    for (name, text, expected) in [
        ("late-battery", "on-battery { lock { at 5s } }", "too early"),
        (
            "late-profile",
            "profile \"a\" { lock { at 5s } }",
            "too early",
        ),
    ] {
        let error = load(name, &format!("{main}\n{text}")).unwrap_err();
        assert!(error.contains(expected), "{error}");
        assert!(error.contains(&format!("{name}.kugi:3")), "{error}");
    }
    let text = "lock { at 5m }\nprofile \"a\" { lock { at 6m } }";
    let error = load("late-main", text).unwrap_err();
    assert!(error.contains("late-main.kugi:2"), "{error}");
}

#[test]
fn notification_settings_change_one_by_one() {
    let text = r#"
notifications { resume false, icon "main" }
on-battery { notifications { icon "battery" } }
profile "tv" { notifications { resume true } }
profile "own" { inherit false }
"#;
    let config = load("notifications", text).unwrap();
    let settings = |mode: &Mode| {
        let settings = &config.settings(mode).notifications;
        (settings.resume, settings.icon.clone())
    };
    assert_eq!(settings(&Mode::default()), (false, "main".into()));
    assert_eq!(settings(&on_battery(None)), (false, "battery".into()));
    assert_eq!(settings(&with_profile("tv")), (true, "main".into()));
    assert_eq!(settings(&on_battery(Some("tv"))), (true, "battery".into()));
    assert_eq!(settings(&with_profile("own")), (true, "stasis".into()));
}

#[test]
fn whether_programs_count_can_change_per_mode() {
    let text = r#"
keep-awake { inhibitors false }
on-battery { keep-awake { inhibitors true } }
profile "same" {}
profile "own" { inherit false }
"#;
    let config = load("inhibitors", text).unwrap();
    let count = |mode: &Mode| config.settings(mode).keep_awake.inhibitors;
    assert!(!count(&Mode::default()));
    assert!(!count(&with_profile("same")));
    assert!(count(&on_battery(None)));
    assert!(count(&with_profile("own")));
}

#[test]
fn log_takes_only_the_four_levels() {
    for level in ["error", "warn", "info", "debug"] {
        load("level", &format!("log \"{level}\"")).unwrap();
    }
    assert!(load("level", r#"log "quiet""#).is_err());
}

#[test]
fn run_on_changes_one_command_at_a_time() {
    let config = load(
        "run-on",
        r#"
run-on { start "true", ac "echo ac", battery "echo low" }
on-battery { run-on { battery "echo battery" } }
profile "tv" { run-on { ac "echo tv" } }
profile "own" { inherit false }
"#,
    )
    .unwrap();
    let commands = &config.settings(&on_battery(Some("tv"))).run_on;
    assert_eq!(commands.start.as_deref(), Some("true"));
    assert_eq!(commands.ac.as_deref(), Some("echo tv"));
    assert_eq!(commands.battery.as_deref(), Some("echo battery"));
    assert_eq!(
        config.settings(&with_profile("own")).run_on,
        Default::default()
    );
    assert!(load("unknown-event", r#"run-on { plug "true" }"#).is_err());
}

#[test]
fn a_mistake_in_when_closed_names_both_choices() {
    let error = load("lid-error", r#"lid { when-closed "wait" }"#).unwrap_err();
    for word in ["when-closed", "pause", "run"] {
        assert!(error.contains(word), "{error}");
    }
}

#[test]
fn lid_commands_can_stand_alone() {
    load("lid-only", r#"lid { on-open "true" }"#).unwrap();
}

#[test]
fn lid_settings_change_one_at_a_time() {
    use config::WhenClosed::{Pause, Run};
    let config = load(
        "lid",
        r#"
lid { on-close "echo close", on-open "echo open" }
on-battery { lid { when-closed "run", on-open "echo battery" } }
profile "work" { lid { on-close "true" } }
profile "empty" { inherit false }
"#,
    )
    .unwrap();
    assert_eq!(config.settings(&Mode::default()).lid.when_closed, Pause);
    let lid = &config.settings(&on_battery(Some("work"))).lid;
    assert_eq!(lid.on_open.as_deref(), Some("echo battery"));
    assert_eq!(lid.on_close.as_deref(), Some("true"));
    assert_eq!(lid.when_closed, Run);
    assert_eq!(
        config.settings(&on_battery(Some("empty"))).lid,
        config::Lid::default()
    );
}

#[test]
fn copies_from_before_lid_settings_still_load() {
    let settings: config::Settings = serde_json::from_str(
        r#"{"steps":[],"sleep":{"lock_first":true,"before":null,"after":null}}"#,
    )
    .unwrap();
    assert_eq!(settings.lid, config::Lid::default());
}

#[test]
fn a_gamepad_counts_unless_switched_off() {
    let text = r#"
on-battery { keep-awake { gamepad false } }
profile "play" { keep-awake { gamepad true } }
"#;
    let config = load("gamepad", text).unwrap();
    let counts = |mode: &Mode| config.settings(mode).keep_awake.gamepad;
    assert!(counts(&Mode::default()));
    assert!(!counts(&on_battery(None)));
    assert!(counts(&on_battery(Some("play"))));
}

#[test]
fn games_count_by_default_and_profiles_replace_both_lists() {
    let config = load(
        "games",
        r#"
keep-awake { extra-games ["Foo?", "/games/bar"] }
ignore { games ["aseprite"] }
profile "off" { keep-awake { games false, extra-games [] }, ignore { games ["Steam"] } }
"#,
    )
    .unwrap();
    let main = config.settings(&Mode::default());
    assert!(main.keep_awake.games);
    assert_eq!(main.keep_awake.extra_games, ["Foo?", "/games/bar"]);
    assert_eq!(main.ignore.games, ["aseprite"]);
    let off = config.settings(&with_profile("off"));
    assert!(!off.keep_awake.games && off.keep_awake.extra_games.is_empty());
    assert_eq!(off.ignore.games, ["Steam"]);
    for bad in [
        r#"ignore { games [" "] }"#,
        r#"keep-awake { extra-games [""] }"#,
    ] {
        assert!(load("empty-game", bad).is_err());
    }
}

#[test]
fn the_move_from_1_7_adds_up_the_timeouts() {
    let guide = std::fs::read_to_string("docs/moving-from-1.7.md").unwrap();
    let (_, example) = guide.split_once("```kugi\n:: version 1\n").unwrap();
    let (example, _) = example.split_once("```").unwrap();
    let config = load("migration", example).unwrap();
    assert!(config.warnings.is_empty());
    assert_eq!(
        config.settings(&Mode::default()).order(),
        "dim at 5m → lock at 10m → suspend at 11m"
    );
}

#[test]
fn an_empty_command_is_a_mistake() {
    for text in [
        r#"lock { at 5m, run "" }"#,
        r#"lock { at 5m, run "true", resume " " }"#,
        r#"sleep { before "" }"#,
        r#"run-on { ac "" }"#,
        r#"lid { on-close "" }"#,
    ] {
        let error = load("empty-command", text).unwrap_err();
        assert!(error.contains("command can't be empty"), "{error}");
    }
}

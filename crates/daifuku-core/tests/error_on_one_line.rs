// A key or value echoed in an error stays on one line, with its line break written as in the file.
use daifuku_core::config::{Config, ConfigError};

fn one_line(error: &ConfigError, echoed: &str) {
    let text = error.to_string();
    assert!(!text.contains('\n') && !text.contains('\r'), "{text:?}");
    assert!(text.contains(echoed), "{text:?}");
}

fn refused(text: &str) -> ConfigError {
    Config::from_json(text).unwrap_err()
}

#[test]
fn an_unknown_key() {
    one_line(&refused(r#"{"ho\nd": 1}"#), r"`ho\nd`");
    one_line(&refused(r#"{"ho\r\nd": 1}"#), r"`ho\r\nd`");
}

#[test]
fn an_unknown_value() {
    one_line(
        &refused(r#"{"border": {"palette": "cat\nppuccin"}}"#),
        r"`cat\nppuccin`",
    );
}

#[test]
fn a_hotkey() {
    one_line(
        &refused(r#"{"hotkeys": {"snap": "ctrl + home\nend"}}"#),
        r"`ctrl + home\nend`",
    );
}

#[test]
fn an_account_name_and_its_folder() {
    one_line(
        &refused(r#"{"accounts": {"wo\nrk": {}}}"#),
        r"account `wo\nrk`",
    );
    one_line(
        &refused(r#"{"accounts": {"work": {"claude": "rel\native"}}}"#),
        r"`rel\native` is not a full path",
    );
}

#[test]
fn a_fleet_name() {
    one_line(
        &refused(r#"{"fleets": [{"name": "a\nb", "count": 99}]}"#),
        r"fleet `a\nb`",
    );
    one_line(
        &refused(r#"{"fleets": [{"name": "a\nb"}, {"name": "a\nb"}]}"#),
        r"`a\nb`",
    );
}

#[test]
fn a_monitor_an_area_and_a_colour() {
    one_line(
        &refused(r#"{"fleets": [{"name": "a", "monitor": "si\nde"}]}"#),
        r"si\nde",
    );
    one_line(
        &refused(r#"{"fleets": [{"name": "a", "area": "le\nft"}]}"#),
        r"le\nft",
    );
    one_line(
        &refused(r##"{"border": {"colours": {"working": "#ff\n00"}}}"##),
        r"#ff\n00",
    );
}

#[test]
fn every_error_that_echoes_the_file() {
    let s = || "x\ny".to_owned();
    let errors = [
        ConfigError::Parse(s()),
        ConfigError::Colour(s()),
        ConfigError::DuplicateFleet(s()),
        ConfigError::Count {
            name: s(),
            count: 99,
        },
        ConfigError::Monitor {
            name: s(),
            text: s(),
        },
        ConfigError::AreaName(s()),
        ConfigError::Area {
            name: s(),
            reason: s(),
        },
        ConfigError::PriorityWithoutCommand(s()),
        ConfigError::ResumeWithoutCommand(s()),
        ConfigError::Hotkey {
            text: s(),
            reason: s(),
        },
        ConfigError::DuplicateHotkey {
            key: s(),
            first: s(),
            second: s(),
        },
        ConfigError::With {
            name: s(),
            other: s(),
            reason: "itself",
        },
        ConfigError::UnknownAccount {
            name: s(),
            account: s(),
        },
        ConfigError::Backlog(s()),
        ConfigError::Account {
            name: s(),
            reason: s(),
        },
    ];
    for error in &errors {
        one_line(error, r"x\ny");
    }
}

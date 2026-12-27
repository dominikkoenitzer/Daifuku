// A list where an object belongs is refused with its line, at every depth, not read by position.
use daifuku_core::config::{Config, ConfigError};

fn refused_on_line_two(text: &str) {
    match Config::from_json(text) {
        Err(ConfigError::Parse(message)) => assert!(
            message.starts_with("expected an object in { }, not a list at line 2 column "),
            "{text}: {message}"
        ),
        other => panic!("{text}: {other:?}"),
    }
}

#[test]
fn gaps() {
    refused_on_line_two("{\"gaps\":\n[1, 2]}");
    refused_on_line_two("{\"gaps\":\n[]}");
}

#[test]
fn border() {
    refused_on_line_two("{\"border\":\n[]}");
    refused_on_line_two("{\"border\":\n[4]}");
}

#[test]
fn border_colours() {
    refused_on_line_two("{\"border\":{\"colours\":\n[]}}");
    refused_on_line_two("{\"border\":{\"colours\":\n[\"#ff0000\"]}}");
}

#[test]
fn hotkeys() {
    refused_on_line_two("{\"hotkeys\":\n[]}");
    refused_on_line_two("{\"hotkeys\":\n[\"alt+1\"]}");
}

#[test]
fn fleet() {
    refused_on_line_two("{\"fleets\":[\n[]]}");
    refused_on_line_two("{\"fleets\":[\n[\"a\", 2]]}");
}

#[test]
fn fleet_shape() {
    refused_on_line_two("{\"fleets\":[{\"shape\":\n[2, 3]}]}");
}

#[test]
fn account() {
    refused_on_line_two("{\"accounts\":{\"a\":\n[\"C:\\\\work\"]}}");
}

#[test]
fn account_stop_at_rule() {
    refused_on_line_two("{\"accounts\":{\"a\":{\"claude\":\"C:\\\\work\",\"stop_at\":[\n[90]]}}}");
}

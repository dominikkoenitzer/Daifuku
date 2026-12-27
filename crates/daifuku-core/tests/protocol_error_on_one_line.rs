// A name echoed by the protocol reader stays on one line, with its line break written as in the line.
use daifuku_core::protocol::{Request, Response, from_line};

fn one_line(text: &str, echoed: &str) {
    assert!(!text.contains('\n') && !text.contains('\r'), "{text:?}");
    assert!(text.contains(echoed), "{text:?}");
}

#[test]
fn an_unknown_command() {
    let error = from_line::<Request>(r#"{"command":"focus\nnow"}"#).unwrap_err();
    one_line(&error.to_string(), r"unknown variant `focus\nnow`");
    let error = from_line::<Request>(r#"{"command":"focus\r\nnow"}"#).unwrap_err();
    one_line(&error.to_string(), r"unknown variant `focus\r\nnow`");
}

#[test]
fn an_unknown_result() {
    let error = from_line::<Response>(r#"{"result":"sa\nid"}"#).unwrap_err();
    one_line(&error.to_string(), r"unknown variant `sa\nid`");
}

#[test]
fn the_rest_of_the_text_is_as_it_was() {
    let line = r#"{"command":"focus\nnow"}"#;
    let before = serde_json::from_str::<Request>(line)
        .unwrap_err()
        .to_string();
    let after = from_line::<Request>(line).unwrap_err().to_string();
    assert_eq!(after, before.replace('\n', "\\n"));
    assert!(after.ends_with(" at line 1 column 20"), "{after}");
}

#[test]
fn an_error_without_a_line_break_is_as_it_was() {
    for line in [r#"{"command":"focus-next"}"#, r#"{"command":"#, "", "[1]"] {
        let before = serde_json::from_str::<Request>(line).unwrap_err();
        let after = from_line::<Request>(line).unwrap_err();
        assert_eq!(after.to_string(), before.to_string());
        assert_eq!(after.classify(), before.classify());
        assert_eq!(
            (after.line(), after.column()),
            (before.line(), before.column())
        );
    }
}

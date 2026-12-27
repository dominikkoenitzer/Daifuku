// Every config example in the docs loads, and every daemon answer in docs/json-output.md is one the daemon writes.
use daifuku_core::config::Config;
use daifuku_core::protocol::{Response, WindowUsage};
use daifuku_core::usage::{FIVE_HOURS, SEVEN_DAYS, Window};

/// The fenced `json` blocks of a markdown file that are whole objects.
fn objects(markdown: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut open: Option<String> = None;
    for line in markdown.lines() {
        match (&mut open, line.trim()) {
            (None, "```json") => open = Some(String::new()),
            (Some(block), "```") => {
                if block.trim_start().starts_with('{') {
                    blocks.push(block.clone());
                }
                open = None;
            }
            (Some(block), _) => {
                block.push_str(line);
                block.push('\n');
            }
            (None, _) => {}
        }
    }
    blocks
}

fn check(name: &str, markdown: &str) {
    let blocks = objects(markdown);
    assert!(!blocks.is_empty(), "{name} has no config example");
    for block in blocks {
        // Claude Code's own settings, shown for its status line.
        if block.contains("\"statusLine\"") {
            continue;
        }
        // A drive letter is a full path on Windows alone.
        let text = if cfg!(windows) {
            block.clone()
        } else {
            block.replace("C:\\\\", "/")
        };
        if let Err(e) = Config::from_json(&text) {
            panic!("an example in {name} does not load: {e}\n{block}");
        }
    }
}

#[test]
fn the_readme_config_examples_load() {
    check("README.md", include_str!("../../../README.md"));
}

#[test]
fn the_configuration_doc_examples_load() {
    check(
        "docs/configuration.md",
        include_str!("../../../docs/configuration.md"),
    );
}

#[test]
fn the_daemon_answers_in_the_json_doc_read_and_write_back_the_same() {
    let mut answers = 0;
    for block in objects(include_str!("../../../docs/json-output.md")) {
        let doc: serde_json::Value = serde_json::from_str(&block).expect("an example is JSON");
        // The command line writes these itself; they are not the daemon's.
        match doc.get("result").and_then(|r| r.as_str()) {
            None | Some("waited" | "local_status") => continue,
            Some(_) => answers += 1,
        }
        let answer: Response = serde_json::from_value(doc.clone()).unwrap_or_else(|e| {
            panic!("an answer in docs/json-output.md does not read: {e}\n{block}")
        });
        let written = serde_json::to_value(&answer).expect("an answer writes");
        assert_eq!(written, doc, "the daemon writes this answer otherwise");
        if let Response::Status(status) = answer {
            // The daemon works out every window of a status at one moment.
            let mut moments = Vec::new();
            for account in status.usage {
                moments.extend(check_pace(account.five_hour, FIVE_HOURS));
                moments.extend(check_pace(account.seven_day, SEVEN_DAYS));
            }
            moments.sort_unstable();
            moments.dedup();
            assert!(
                moments.len() <= 1,
                "the windows in the status example are seen at different moments: {moments:?}"
            );
        }
    }
    assert!(answers > 0, "docs/json-output.md has no daemon answer");
}

/// A window's pace is the one the daemon works out for the time it reports.
/// Gives that time, when the window has not reset.
fn check_pace(window: Option<WindowUsage>, length: u64) -> Option<u64> {
    let w = window?;
    let left = w.resets_in_seconds?;
    let reported = Window {
        used: w.used,
        resets_at: w.resets_at,
    };
    assert_eq!(
        w.pace,
        reported.pace(length, w.resets_at - left),
        "the pace of a window in the status example"
    );
    Some(w.resets_at - left)
}

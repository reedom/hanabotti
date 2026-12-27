use super::*;

fn words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_string).collect()
}

#[test]
fn ports_of_the_others_are_refused() {
    for port in [server::PORT, stage::PORT] {
        assert!(parse(&words(&format!("start --port {port}"))).is_err());
    }
    let start = parse(&words("start --terminal orca --folder /w --port 50000 --fresh --no-app")).unwrap();
    let options = Options {
        terminal: Some("orca".into()),
        folder: Some("/w".into()),
        port: Some(50_000),
        is_fresh: true,
        has_no_app: true,
    };
    assert_eq!(start, Action::Start(options));
    for wrong in ["", "next", "stop --fresh", "start S1", "start --folder"] {
        assert!(parse(&words(wrong)).is_err(), "{wrong}");
    }
}

#[test]
fn settings_of_the_last_time_stay_until_others_are_named() {
    let directory = tempfile::tempdir().unwrap();
    let named = |terminal: &str| Options {
        terminal: Some(terminal.into()),
        folder: Some(directory.path().into()),
        ..Options::default()
    };
    assert!(settings(&Options::default(), None).is_err());
    let first = settings(&named("orca"), None).unwrap();
    assert_eq!(Config::parse(&first).unwrap().terminal.name(), "Orca");
    assert_eq!(settings(&Options::default(), Some(&first)).unwrap(), first);
    let other = settings(&Options { terminal: Some("cmux".into()), ..Options::default() }, Some(&first)).unwrap();
    assert_eq!(Config::parse(&other).unwrap().terminal.name(), "cmux");
    let tmux = settings(&named("tmux"), None).unwrap();
    assert_eq!(Config::parse(&tmux).unwrap().terminal.name(), "tmux");
    let unknown = settings(&named("xterm"), None).unwrap();
    assert!(Config::parse(&unknown).is_err());
}

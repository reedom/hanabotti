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

#[tokio::test]
async fn only_a_tab_out_of_sight_comes_with_a_command() {
    let (_directory, tmux) = crate::tmux::tests::listing("12-34 %5 $3 @1 0 000 1");
    let (_other, gone) = crate::tmux::tests::listing("12-34 %6 $3 @1 0 000 1");
    let (_rex, rex) = crate::rex::tests::fake_rex("exit 1");
    let place = async |terminal: Chosen, block: &str, is_new: bool| {
        let (_directory, mut ledger) = crate::ledger::tests::ledger();
        let work = ledger.start_concierge(1).unwrap();
        let session = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
        ledger.set_block(session, block, "place").unwrap();
        agent::concierge_place(&terminal, &Mutex::new(ledger), is_new).await.unwrap()
    };
    let block = crate::tmux::tests::BLOCK;
    for is_new in [true, false] {
        let text = place(Chosen::Tmux(tmux.clone()), block, is_new).await;
        // On a line of its own, to be copied.
        assert!(text.contains("つなぐまで見えない") && text.ends_with("\n  tmux attach -t '$3'"), "{text}");
        let text = place(Chosen::Tmux(gone.clone()), block, is_new).await;
        assert!(text.contains("「tmux で開く」") && !text.contains("attach"), "{text}");
    }
    assert_eq!(
        place(Chosen::Rex(rex.clone()), "block:1", true).await,
        "総合コンシェルジュを、Rex の新しいタブで始めた。仕事は、そこで頼む"
    );
    assert_eq!(
        place(Chosen::Rex(rex), "block:1", false).await,
        "総合コンシェルジュは、Rex の前のタブで続いている。仕事は、そこで頼む"
    );
}

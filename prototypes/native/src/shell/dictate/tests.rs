use super::*;
use crate::{
    dictation::tests::{SPEECH, serve},
    paint::Canvas,
    shell::{Config, Event, route::Page},
    ui::{Effect, Screen},
};
use serde_json::json;
use std::sync::{Arc, Mutex, mpsc};

const TALK: PhysicalKey = PhysicalKey::Code(KeyCode::ControlRight);
const OTHER: PhysicalKey = PhysicalKey::Code(KeyCode::KeyK);
const ESCAPE: PhysicalKey = PhysicalKey::Code(KeyCode::Escape);
const CTRL: ModifiersState = ModifiersState::CONTROL;
const NONE: ModifiersState = ModifiersState::empty();

fn shell(url: &str, recorder: &str) -> (Shell, mpsc::Receiver<Event>) {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let root = std::env::temp_dir().join(format!("superlab-dictate-{}", std::process::id()));
    let config = Config { root, hub: String::new(), code: None, bots: None, stdin: false };
    let mut shell = Shell::new(config, Arc::new(move |event| tx.lock().unwrap().send(event).is_ok()));
    shell.login = None;
    shell.settings.set_dictation(url);
    shell.dictation.recorder = Recorder::new("sh", &["-c", recorder]);
    (shell, rx)
}

fn press(shell: &mut Shell, key: PhysicalKey, mods: ModifiersState) -> bool {
    shell.push_to_talk(key, key == ESCAPE, true, false, mods)
}

fn release(shell: &mut Shell, key: PhysicalKey) -> bool {
    shell.push_to_talk(key, key == ESCAPE, false, false, NONE)
}

/// Holds Right Ctrl past the arming delay so the recorder starts.
fn hold(shell: &mut Shell) {
    assert!(press(shell, TALK, CTRL));
    assert_eq!(shell.dictating(), None, "the microphone opened before the hold was armed");
    assert_eq!(shell.dictation_deadline(Instant::now() + ARM), None);
    assert_eq!(shell.dictating(), Some(true));
}

fn talk(shell: &mut Shell) {
    hold(shell);
    std::thread::sleep(Duration::from_millis(300));
    assert!(release(shell, TALK), "the push-to-talk release reached the page");
}

/// Hands dictation replies back to the shell as the event loop would. Hub replies are dropped.
fn deliver(shell: &mut Shell, rx: &mpsc::Receiver<Event>) {
    loop {
        if let Event::Worker(ticket, reply @ (Reply::Dictation(_) | Reply::Recorded)) =
            rx.recv_timeout(Duration::from_secs(10)).expect("no dictation reply")
        {
            let done = matches!(reply, Reply::Dictation(_));
            shell.event(Event::Worker(ticket, reply));
            if done || shell.dictating().is_none() {
                return;
            }
        }
    }
}

fn quiet(rx: &mpsc::Receiver<Event>) {
    let deadline = Instant::now() + Duration::from_millis(500);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if let Ok(Event::Worker(_, Reply::Dictation(_))) = rx.recv_timeout(left) {
            panic!("a cancelled dictation was transcribed");
        }
    }
}

#[test]
fn held_key_dictates_into_every_native_field_at_the_caret() {
    let text = r#"{"text":"Ask not. Не питай."}"#;
    let fake = serve(vec![(200, text); 4]);
    let (mut shell, rx) = shell(&fake.url, SPEECH);

    shell.navigate(Page::Notes.into(), true, false);
    let mut canvas = Canvas::new();
    canvas.start(1440, 900, 1.);
    shell.draw(&mut canvas);
    shell.input(Input::Shortcut('f'));
    assert!(shell.focused);
    talk(&mut shell);
    deliver(&mut shell, &rx);
    assert_eq!(shell.screens.notes.typed().0, "Ask not. Не питай.");

    shell.input(Input::Shortcut('n'));
    shell.input(Input::Text("/demo/dictated".into()));
    shell.input(Input::Enter);
    shell.input(Input::Text("Intro ".into()));
    assert!(shell.focused);
    talk(&mut shell);
    assert_eq!(shell.dictating(), Some(false));
    deliver(&mut shell, &rx);
    assert_eq!(shell.dictating(), None);
    assert_eq!(shell.screens.notes.typed().1, "# dictated\n\nIntro Ask not. Не питай.");
    assert!(shell.notice.is_none());
    let (head, body) = fake.requests.recv().unwrap();
    assert!(head.starts_with("POST /v1/audio/transcriptions "));
    assert!(body.windows(4).any(|w| w == b"RIFF"));

    shell.palette();
    shell.input(Input::Text("go ".into()));
    talk(&mut shell);
    deliver(&mut shell, &rx);
    assert_eq!(shell.search.as_ref().unwrap().typed(), "go Ask not. Не питай.");
    shell.close_overlay();

    shell.navigate(Page::Bots.into(), true, false);
    let bots = &mut shell.screens.bots;
    let get =
        |effects: Vec<Effect>| effects.into_iter().find_map(|e| if let Effect::Get(p) = e { Some(p) } else { None });
    let list = get(bots.enter("")).unwrap();
    let roster = json!({"bots":[{"id":"a","name":"Alpha","main":true}],"capabilities":{"send":true}});
    let chat = get(bots.update(&list, 200, roster)).unwrap();
    bots.update(&chat, 200, json!({"bot":"a","messages":[]}));
    shell.input(Input::Enter);
    assert!(shell.focused);
    talk(&mut shell);
    deliver(&mut shell, &rx);
    assert_eq!(shell.screens.bots.typed(), "Ask not. Не питай.");
}

#[test]
fn escape_cancels_and_other_keys_turn_the_hold_into_a_chord() {
    let fake = serve(vec![(200, r#"{"text":"late"}"#)]);
    let (mut shell, rx) = shell(&fake.url, SPEECH);
    shell.palette();

    // Right Ctrl with another key is an ordinary shortcut. The microphone never opens.
    assert!(press(&mut shell, TALK, CTRL));
    assert!(!press(&mut shell, OTHER, CTRL), "the chord's key was swallowed");
    assert_eq!(shell.dictation_deadline(Instant::now() + ARM), None);
    assert_eq!(shell.dictating(), None);
    assert!(release(&mut shell, TALK));
    // A tap ends before the microphone opens.
    assert!(press(&mut shell, TALK, CTRL));
    assert!(release(&mut shell, TALK));
    assert_eq!(shell.dictation_deadline(Instant::now() + ARM), None);
    assert_eq!(shell.dictating(), None);

    // Escape while recording cancels and does not close the palette under it.
    hold(&mut shell);
    assert!(shell.push_to_talk(TALK, false, true, true, CTRL), "a held repeat reached the page");
    assert!(press(&mut shell, ESCAPE, CTRL));
    assert!(!release(&mut shell, ESCAPE));
    assert_eq!(shell.dictating(), None);
    assert!(shell.search.is_some());
    assert!(release(&mut shell, TALK));
    quiet(&rx);

    // Escape while transcribing drops the text, even one that arrives afterwards.
    talk(&mut shell);
    assert!(press(&mut shell, ESCAPE, NONE));
    assert_eq!(shell.dictating(), None);
    quiet(&rx);
    shell.event(Event::Worker(std::sync::Weak::new(), Reply::Dictation(Ok("late".into()))));
    assert_eq!(shell.search.as_ref().unwrap().typed(), "");
    assert!(shell.notice.is_none());
    assert!(shell.search.is_some());
}

#[test]
fn failures_insert_nothing_and_leave_one_line() {
    let fake = serve(vec![(500, "{}"), (200, r#"{"text":"moved"}"#)]);
    let (mut shell, rx) = shell(&fake.url, SPEECH);
    shell.palette();
    talk(&mut shell);
    deliver(&mut shell, &rx);
    assert_eq!(shell.notice, Some("Transcription failed"));
    assert_eq!(shell.search.as_ref().unwrap().typed(), "");
    shell.input(Input::Text("x".into()));
    assert_eq!(shell.notice, None);

    // The text never follows focus to another field.
    talk(&mut shell);
    shell.close_overlay();
    shell.palette();
    deliver(&mut shell, &rx);
    assert_eq!(shell.notice, Some("Dictation discarded after focus moved"));
    assert_eq!(shell.search.as_ref().unwrap().typed(), "");

    shell.dictation.recorder = Recorder::new("/nonexistent/pw-record", &[]);
    assert!(press(&mut shell, TALK, CTRL));
    shell.dictation_deadline(Instant::now() + ARM);
    assert_eq!((shell.dictating(), shell.notice), (None, Some("Dictation needs pw-record")));
    assert!(release(&mut shell, TALK));

    shell.dictation.recorder = Recorder::new("sh", &["-c", "echo busy >&2; exit 1"]);
    hold(&mut shell);
    deliver(&mut shell, &rx);
    assert_eq!((shell.dictating(), shell.notice), (None, Some("Microphone unavailable")));
    assert!(release(&mut shell, TALK));
    assert_eq!(shell.search.as_ref().unwrap().typed(), "");

    // Leaving the window cancels a recording; its release may never arrive.
    shell.dictation.recorder = Recorder::new("sh", &["-c", SPEECH]);
    hold(&mut shell);
    shell.window_blur();
    assert_eq!(shell.dictating(), None);
    assert!(!release(&mut shell, TALK));
    quiet(&rx);
}

#[test]
fn without_a_url_or_a_text_field_right_ctrl_stays_a_plain_key() {
    let fake = serve(vec![]);
    let (mut shell, _rx) = shell("", SPEECH);
    shell.palette();
    assert!(!press(&mut shell, TALK, CTRL));
    assert!(!release(&mut shell, TALK));

    shell.settings.set_dictation("http://192.168.1.5:8090/v1/audio/transcriptions");
    assert!(!press(&mut shell, TALK, CTRL), "audio may not cross a network unencrypted");

    shell.settings.set_dictation(&fake.url);
    assert!(!press(&mut shell, TALK, CTRL | ModifiersState::SHIFT));
    shell.close_overlay();
    assert!(!shell.focused);
    assert!(!press(&mut shell, TALK, CTRL), "nothing is focused");
    // A guest page without a focused editor is not a target either.
    shell.route = Page::Code.into();
    assert!(shell.guest());
    assert!(!press(&mut shell, TALK, CTRL));
    shell.route = Page::Notes.into();
    shell.login = Some(super::super::SignIn::new(String::new()));
    shell.focus(true);
    assert!(!press(&mut shell, TALK, CTRL), "the sign-in page has no dictation");
}

#[test]
fn a_hidden_window_never_opens_the_microphone() {
    let (mut shell, rx) = shell("http://127.0.0.1:1/v1/audio/transcriptions", SPEECH);
    shell.palette();
    // Hidden before the hold arms: its release may be lost, so showing the window again opens nothing.
    assert!(press(&mut shell, TALK, CTRL));
    shell.occlude(true);
    shell.occlude(false);
    assert_eq!(shell.dictation_deadline(Instant::now() + ARM), None);
    assert_eq!(shell.dictating(), None);
    assert!(!release(&mut shell, TALK));
    // The event loop's own deadline pass sees a hidden window before anything else.
    assert!(press(&mut shell, TALK, CTRL));
    shell.occluded = true;
    shell.deadline();
    shell.occluded = false;
    assert_eq!(shell.dictation_deadline(Instant::now() + ARM), None);
    assert_eq!(shell.dictating(), None);
    shell.dictation_blur();
    // Hidden while recording.
    hold(&mut shell);
    shell.occlude(true);
    assert_eq!(shell.dictating(), None);
    shell.occlude(false);
    quiet(&rx);
}

#[test]
fn the_quit_prompt_and_quitting_end_a_dictation() {
    let (mut shell, rx) = shell("http://127.0.0.1:1/v1/audio/transcriptions", SPEECH);
    shell.navigate(Page::Notes.into(), true, false);
    shell.input(Input::Shortcut('n'));
    shell.input(Input::Text("/demo/unsaved".into()));
    shell.input(Input::Enter);
    shell.input(Input::Text("draft".into()));
    hold(&mut shell);
    shell.close_requested();
    assert!(shell.chrome.confirm.is_some() && !shell.quit);
    assert_eq!(shell.dictating(), None, "recording continued behind the quit prompt");
    assert!(release(&mut shell, TALK));
    quiet(&rx);
    drop(shell);

    let (mut idle, rx) = super::tests::shell("http://127.0.0.1:1/v1/audio/transcriptions", SPEECH);
    idle.palette();
    talk(&mut idle);
    assert_eq!(idle.dictating(), Some(false));
    idle.close_requested();
    assert!(idle.quit);
    assert_eq!(idle.dictating(), None, "a transcription outlived quitting");
    quiet(&rx);
}

#[test]
fn the_reauthentication_prompt_is_never_dictated() {
    let (mut shell, _rx) = shell("http://127.0.0.1:1/v1/audio/transcriptions", SPEECH);
    shell.proof =
        Some(super::super::Proof::new("http://127.0.0.1:1", "/api/maintenance/apply".into(), json!({}), json!({})));
    shell.focus(true);
    assert!(!press(&mut shell, TALK, CTRL));
}

#[test]
fn a_stalled_recorder_is_stopped_by_the_clock_and_a_slip_says_nothing() {
    let pid = std::env::temp_dir().join(format!("superlab-stalled-{}", std::process::id()));
    let script = format!("echo $$ > '{}'; exec sleep 30", pid.display());
    let (mut shell, rx) = shell("http://127.0.0.1:1/v1/audio/transcriptions", &script);
    shell.dictation.recorder = Recorder::new("sh", &["-c", &script]).limit(Duration::from_millis(1500));
    shell.palette();
    hold(&mut shell);
    let deadline = shell.dictation_deadline(Instant::now()).expect("a recording has a deadline");
    assert!(deadline <= Instant::now() + Duration::from_millis(1500));
    std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
    let pid: u32 = std::fs::read_to_string(&pid).unwrap().trim().parse().unwrap();
    // The key is still down. The clock ends the recording anyway.
    assert_eq!(shell.dictation_deadline(Instant::now()), None);
    assert_eq!(shell.dictating(), Some(false));
    deliver(&mut shell, &rx);
    assert_eq!(shell.notice, Some("Microphone unavailable"));
    // SAFETY: signal 0 only checks that the process exists.
    assert_ne!(unsafe { libc::kill(pid as libc::pid_t, 0) }, 0, "the stalled recorder is still running");
    assert!(release(&mut shell, TALK));

    shell.notice = None;
    shell.dictation.recorder = Recorder::new("sh", &["-c", "exec sleep 30"]);
    talk(&mut shell);
    deliver(&mut shell, &rx);
    assert_eq!((shell.dictating(), shell.notice), (None, None));
}

#[test]
fn dictations_in_a_row_are_separate_words() {
    let fake = serve(vec![
        (200, r#"{"text":"open storage"}"#),
        (200, r#"{"text":"reboot hvx3"}"#),
        (200, r#"{"text":"note"}"#),
    ]);
    let (mut shell, rx) = shell(&fake.url, SPEECH);
    shell.palette();
    for _ in 0..2 {
        talk(&mut shell);
        deliver(&mut shell, &rx);
    }
    assert_eq!(shell.search.as_ref().unwrap().typed(), "open storage reboot hvx3");
    shell.input(Input::Text(" (".into()));
    talk(&mut shell);
    deliver(&mut shell, &rx);
    assert_eq!(shell.search.as_ref().unwrap().typed(), "open storage reboot hvx3 (note");
    let after = |c| crate::dictation::spaced(c, "x".into());
    assert_eq!(
        [None, Some(' '), Some('\n'), Some('"'), Some('«'), Some('['), Some('.'), Some('ї')].map(after),
        ["x", "x", "x", "x", "x", "x", " x", " x"]
    );
}

#[test]
#[ignore = "requires sandboxed Chromium"]
fn chromium_basic_prompt_refuses_dictation_in_both_fields() {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/", server.local_addr().unwrap());
    let (mut app, rx) = shell("http://127.0.0.1:1/v1/audio/transcriptions", SPEECH);
    std::thread::spawn(move || {
        for mut stream in server.incoming().flatten() {
            if BufReader::new(&stream).read_line(&mut String::new()).is_err() {
                continue;
            }
            let _ = stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"fixture\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            break;
        }
    });
    app.navigate(Page::Browser.into(), true, false);
    app.host.browser.open_url(url);
    app.host.drain_browser_commands();
    let mut canvas = Canvas::new();
    let until = Instant::now() + Duration::from_secs(10);
    while !app.host.basic_prompt() {
        canvas.start(1440, 900, 1.);
        app.draw(&mut canvas);
        if let Ok(Event::Guest) = rx.recv_timeout(Duration::from_millis(25)) {
            app.event(Event::Guest);
        }
        assert!(Instant::now() < until, "missing Basic prompt");
    }
    assert!(app.focused);
    assert!(!press(&mut app, TALK, CTRL));
    app.input(Input::Tab);
    assert!(app.host.basic_prompt() && app.focused);
    assert!(!press(&mut app, TALK, CTRL));
    app.input(Input::Escape);
    assert!(!app.host.basic_prompt() && !app.focused);
}

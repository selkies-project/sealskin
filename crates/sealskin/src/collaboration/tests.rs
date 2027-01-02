// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a room tells each participant, as the Python server's `test_collaboration_tokens.py`
//! holds it, and the slot and token table helpers.

use serde_json::{Value, json};

use super::*;

fn connection(rooms: &Rooms, public_id: &str) -> (Connection, Inbox) {
    let (sender, receiver) = outbox();
    let connection = Connection {
        id: rooms.next_id(),
        sender,
        username: String::new(),
        public_id: public_id.into(),
        has_joined: true,
        camera: false,
        mic: false,
        last_username_change: 0.0,
        closed: false,
    };
    (connection, receiver)
}

fn drained(receiver: &mut Inbox) -> Vec<String> {
    let mut sent = Vec::new();
    while let Some(Out::Text(text)) = receiver.try_next() {
        sent.push(text);
    }
    sent
}

#[test]
fn a_viewer_is_told_its_own_token_and_no_other() {
    let rooms = Rooms::default();
    let Value::Object(session) = json!({
        "controller_token": "ctrl-secret",
        "controller_slot": null,
        "designated_speaker": "viewer-two-secret",
        "viewers": [
            { "token": "viewer-one-secret", "username": "Ann", "slot": null, "permission": "readonly" },
            { "token": "viewer-two-secret", "username": "Bo", "slot": 2, "permission": "full" },
        ],
    }) else {
        unreachable!("an object")
    };
    let (controller, mut to_controller) = connection(&rooms, "aa");
    let (one, mut to_one) = connection(&rooms, "bb");
    let (two, mut to_two) = connection(&rooms, "cc");
    {
        let mut held = rooms.held();
        let room = held.entry("s".into()).or_default();
        room.controller = Some(controller);
        room.viewers.insert("viewer-one-secret".into(), one);
        room.viewers.insert("viewer-two-secret".into(), two);
    }
    rooms.broadcast_state("s", &session);
    rooms.broadcast_state("s", &session);
    rooms.broadcast(
        "s",
        &json!({ "type": "resolution_update", "token": "viewer-two-secret", "width": 800, "height": 600 }),
    );
    let seen_one = drained(&mut to_one);
    let seen_two = drained(&mut to_two);
    for (seen, own) in [
        (&seen_one, "viewer-one-secret"),
        (&seen_two, "viewer-two-secret"),
    ] {
        let text = seen.concat();
        assert!(text.contains(own));
        for other in ["ctrl-secret", "viewer-one-secret", "viewer-two-secret"] {
            assert!(
                other == own || !text.contains(other),
                "{own} is told {other}"
            );
        }
    }
    let one: Vec<Value> = seen_one
        .iter()
        .map(|text| serde_json::from_str(text).expect("JSON"))
        .collect();
    assert_eq!(one[0], one[1], "aliases hold across pushes");
    assert_eq!(one[0]["designated_speaker"], one[2]["token"]);
    assert_eq!(one[0]["designated_speaker"], one[0]["viewers"][2]["token"]);
    let controller = drained(&mut to_controller).concat();
    assert!(
        ["ctrl-secret", "viewer-one-secret", "viewer-two-secret"]
            .iter()
            .all(|token| controller.contains(token))
    );
}

#[test]
fn slots_are_named_and_kept_as_the_token_table_keeps_them() {
    assert_eq!(gamepads_text(&[3]), "Gamepad 3");
    assert_eq!(gamepads_text(&[3, 4]), "Gamepads 3 and 4");
    assert_eq!(gamepads_text(&[1, 2, 4]), "Gamepads 1, 2 and 4");
    assert_eq!(held_slots(Some(&json!([1, true, "3", 2.0, 4]))), [1, 4]);
    assert_eq!(slot_value(&[]), Value::Null);
    assert_eq!(slot_value(&[3]), json!(3));
    assert_eq!(slot_value(&[3, 4]), json!([3, 4]));
    for refused in [
        json!(0),
        json!(5),
        json!("3"),
        json!(true),
        json!([1, 2]),
        json!(2.0),
    ] {
        assert!(!valid_slot(&refused), "{refused}");
    }
    let Value::Object(session) = json!({
        "controller_token": "c", "controller_slot": [1, 3], "mk_owner_token": "v2",
        "viewers": [
            { "token": "v1", "slot": null, "admitted": false },
            { "token": "v2", "slot": 2 },
        ],
    }) else {
        unreachable!("an object")
    };
    assert_eq!(
        initial_tokens(&session),
        json!({
            "c": { "role": "controller", "slot": [1, 3], "mk_control": false },
            "v2": { "role": "viewer", "slot": 2, "mk_control": true },
        })
    );
}

#[test]
fn a_rule_turned_off_refuses_the_actions_it_gates() {
    let mut rules = crate::collaboration_profiles::default_rules();
    assert!(
        action_allowed(&rules, Some("send_chat_message"))
            && action_allowed(&rules, Some("client_resolution"))
    );
    rules.insert("chat".into(), json!(false));
    rules.insert("resolution".into(), json!("controller"));
    assert!(!action_allowed(&rules, Some("send_chat_message")));
    assert!(!action_allowed(&rules, Some("request_resolutions")));
    assert!(action_allowed(&rules, Some("video_state")) && action_allowed(&rules, None));
    let Value::Object(session) = json!({ "collaboration_rules": { "chat": false, "unknown": 1 } })
    else {
        unreachable!("an object")
    };
    let kept = rules_of(&session);
    assert_eq!(kept.get("chat"), Some(&json!(false)));
    assert!(kept.get("unknown").is_none() && kept.get("webcams") == Some(&json!(true)));
}

#[tokio::test]
async fn a_socket_that_falls_behind_loses_media_then_is_closed() {
    let rooms = Rooms::default();
    let (connection, mut receiver) = connection(&rooms, "aa");
    for _ in 0..QUEUE {
        connection.send(&json!({ "type": "state" }));
    }
    // A media packet that does not fit is dropped and the socket kept.
    connection
        .sender
        .push(Out::Binary(Bytes::from_static(b"media")));
    assert!(matches!(receiver.next().await, Some(Out::Text(_))));
    connection.send(&json!({ "type": "state" }));
    connection.send(&json!({ "type": "one too many" }));
    // The writer is told to close it, ahead of what is still queued.
    assert!(matches!(receiver.next().await, Some(Out::Close(1013))));
}

#[test]
fn the_rules_gate_the_actions_a_room_takes() {
    let mut rules = crate::collaboration_profiles::default_rules();
    rules.insert("app_switcher".into(), json!(false));
    rules.insert("input_handoff".into(), json!(false));
    rules.insert("resolution".into(), json!("controller"));
    for action in [
        "swap_app",
        "get_apps",
        "assign_mk",
        "client_resolution",
        "request_resolutions",
    ] {
        assert!(!action_allowed(&rules, Some(action)), "{action}");
    }
    for action in ["send_chat_message", "assign_slot", "set_username"] {
        assert!(action_allowed(&rules, Some(action)), "{action}");
    }
}

#[test]
fn collaboration_initial_tokens() {
    let Value::Object(session) = json!({
        "controller_token": "c", "controller_slot": 1, "mk_owner_token": "v1",
        "viewers": [{ "token": "v1", "slot": null }, { "token": "v2", "slot": 2 }],
    }) else {
        unreachable!("an object")
    };
    let tokens = initial_tokens(&session);
    assert_eq!(
        tokens["c"],
        json!({ "role": "controller", "slot": 1, "mk_control": false })
    );
    assert_eq!(tokens["v1"]["mk_control"], json!(true));
    assert_eq!(tokens["v2"]["mk_control"], json!(false));
}

/// A participant holding several slots hands Selkies the list, and one holding one the number it
/// always did.
#[test]
fn collaboration_initial_tokens_slot_lists() {
    let Value::Object(session) = json!({
        "controller_token": "c", "controller_slot": [1],
        "viewers": [{ "token": "v1", "slot": [3, 4] }, { "token": "v2", "slot": [] }],
    }) else {
        unreachable!("an object")
    };
    let tokens = initial_tokens(&session);
    assert_eq!(tokens["c"]["slot"], json!(1));
    assert_eq!(tokens["v1"]["slot"], json!([3, 4]));
    assert_eq!(tokens["v2"]["slot"], Value::Null);
}

#[tokio::test]
async fn a_socket_that_does_not_read_holds_no_more_than_its_bytes() {
    let packet = axum::body::Bytes::from(vec![0; 1024 * 1024]);
    let (sender, mut receiver) = outbox();
    for _ in 0..QUEUE {
        sender.push(Out::Binary(packet.clone()));
    }
    let mut held = 0;
    while let Some(Out::Binary(bytes)) = receiver.try_next() {
        held += bytes.len();
    }
    assert_eq!(held, QUEUE_BYTES / 2);
    // What was written makes room again.
    sender.push(Out::Text("told".into()));
    assert!(matches!(receiver.next().await, Some(Out::Text(_))));
    // Media never takes the place of a text, however large or many its packets are.
    for size in [packet.len(), 1] {
        for _ in 0..QUEUE {
            sender.push(Out::Binary(packet.slice(..size)));
        }
        sender.push(Out::Text("told".into()));
        while let Some(out) = receiver.next().await {
            assert!(!matches!(out, Out::Close(_)));
            if matches!(out, Out::Text(_)) {
                break;
            }
        }
    }
    // A text that does not fit closes the socket, as one past the queue's messages does.
    for _ in 0..8 {
        sender.push(Out::Text("t".repeat(packet.len())));
    }
    sender.push(Out::Text("told".into()));
    assert!(matches!(receiver.next().await, Some(Out::Close(1013))));
}

#[test]
fn media_is_a_cameras_or_a_microphones_and_of_a_cameras_size() {
    let packet = |rest: &[u8]| [b"0123abcd".as_slice(), rest].concat();
    let key = |width: u16, height: u16| {
        let (width, height) = (width.to_le_bytes(), height.to_le_bytes());
        packet(&[
            1, 1, 0x10, 0, 0, 0x9d, 0x01, 0x2a, width[0], width[1], height[0], height[1], 7,
        ])
    };
    assert!(is_media(&key(240, 180)) && is_media(&key(180, 240)));
    assert!(!is_media(&key(16383, 16383)) && !is_media(&key(240, 4000)));
    assert!(!is_media(&key(0, 180)) && !is_media(&key(240, 0)));
    assert!(is_media(&packet(&[1, 0, 0x11, 0, 0])));
    // A key frame that is cut short, or has another start code.
    assert!(!is_media(&packet(&[
        1, 1, 0x10, 0, 0, 0x9d, 0x01, 0x2a, 240, 0, 180
    ])));
    let mut other = key(240, 180);
    other[13] = 0;
    assert!(!is_media(&other));
    for kind in [2, 3, 4] {
        assert!(is_media(&packet(&[kind, 0])));
    }
    assert!(!is_media(&packet(&[5])) && !is_media(&packet(&[])));
}

#[test]
fn nobody_reads_as_the_controller_or_as_somebody_else() {
    for refused in [
        "Controller",
        " CONTROLLER ",
        "Cont\u{200d}roller",
        "Contro\u{ad}ller",
        "Controller\u{3164}",
        "Controller.",
        "(Controller 1)",
        "ControIIer",
        "C0ntro11er",
        "\u{421}ontr\u{43e}ll\u{435}r",
        "\u{ff23}ontroller",
        "\u{200c}\u{fe0f}",
        "\u{115f} \u{2800}",
        "\u{3164}",
        "\u{e0020}",
        "",
    ] {
        assert_eq!(shown_name(refused), None, "{refused:?}");
    }
    for (asked, shown) in [
        ("  Kim \t Lee ", "Kim Lee"),
        ("می\u{200c}خواهم", "می\u{200c}خواهم"),
        ("👩\u{200d}💻", "👩\u{200d}💻"),
        (
            "👨\u{200d}👩\u{200d}👧\u{200d}👦",
            "👨\u{200d}👩\u{200d}👧\u{200d}👦",
        ),
        ("❤\u{fe0f}", "❤\u{fe0f}"),
        ("क्\u{200d}ष", "क्\u{200d}ष"),
        ("The controllers", "The controllers"),
        ("123", "123"),
        ("김", "김"),
    ] {
        assert_eq!(shown_name(asked).as_deref(), Some(shown));
    }
    assert_eq!(looks("Kim"), looks("K\u{200d}\u{456}m"));
    assert_eq!(looks("BILL"), looks("biII"));
    // What is not drawn makes no other name, wherever it stands.
    for unseen in [
        '\u{200c}',
        '\u{200d}',
        '\u{ad}',
        '\u{34f}',
        '\u{fe00}',
        '\u{fe0f}',
        '\u{e0020}',
        '\u{e0100}',
        '\u{3164}',
        '\u{115f}',
        '\u{2800}',
    ] {
        for name in ["Controller", "Bo"] {
            for at in [0, 1, name.len()] {
                let mut with = name.to_owned();
                with.insert(at, unseen);
                let shown = shown_name(&with);
                if name == "Bo" {
                    assert_eq!(looks(&shown.expect("a name")), looks(name), "{with:?}");
                } else {
                    assert_eq!(shown, None, "{with:?}");
                }
            }
        }
    }
    for (one, other) in [
        ("🐱", "🐶"),
        ("Kim", "Kim (2)"),
        ("Ann", "Anna"),
        ("김", "이"),
    ] {
        assert_ne!(looks(one), looks(other));
    }
}

#[test]
fn a_list_is_not_aliased_for_each_who_is_told() {
    let rooms = Rooms::default();
    let token = |index: usize| format!("token-of-{index:04}");
    let mut inboxes = Vec::new();
    for index in 0..500 {
        let (connection, inbox) = connection(&rooms, "aabbccdd");
        inboxes.push(inbox);
        rooms
            .held()
            .entry("s".into())
            .or_default()
            .viewers
            .insert(token(index), connection);
    }
    let viewers: Vec<Value> = (0..600)
        .map(|index| {
            // A name that is written as a token's place in the list.
            let name = format!("\"token\":\"{}\"", rooms.alias("s", &token(7)));
            json!({ "token": token(index), "slot": null, "username": name, "permission": "participant" })
        })
        .collect();
    let session =
        json!({ "controller_token": "c", "designated_speaker": token(7), "viewers": viewers });
    let took = |work: &dyn Fn()| {
        let started = std::time::Instant::now();
        work();
        started.elapsed()
    };
    let told = took(&|| rooms.broadcast_state("s", session.as_object().expect("a map")));
    // A tenth of what each of them on their own would take.
    let each = took(&|| {
        for index in 0..500 * 600 / 10 {
            let _ = rooms.alias("s", &token(index));
        }
    });
    assert!(told < each * 5, "{told:?}, and {each:?} for a tenth");
    let Some(Out::Text(text)) = inboxes[7].try_next() else {
        panic!("the state")
    };
    let told: Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(told["designated_speaker"], token(7));
    for (place, viewer) in told["viewers"]
        .as_array()
        .expect("people")
        .iter()
        .enumerate()
    {
        let seen = viewer["token"].as_str().expect("a token");
        // The controller is the first of the list.
        assert_eq!(seen == token(7), place == 8);
        assert!(place == 8 || seen.starts_with("p-"));
        assert!(
            place == 0
                || viewer["username"]
                    .as_str()
                    .is_some_and(|name| name.contains("p-"))
        );
    }
}

#[test]
fn the_longer_a_rooms_list_the_longer_until_the_next() {
    for (people, least) in [(3, 0.1), (200, 0.1), (1000, 0.8)] {
        let rooms = Rooms::default();
        let wait = loop {
            let wait = rooms.state_due("s", people).expect("none is on its way");
            if !wait.is_zero() {
                break wait.as_secs_f64();
            }
        };
        assert!(wait <= 1.0, "{people}: {wait}");
        assert!(rooms.state_due("s", people).is_none(), "one is on its way");
        rooms.state_sent("s");
        let next = rooms.state_due("s", people).expect("another");
        assert!(next.as_secs_f64() > least, "{people}: {next:?}");
    }
}

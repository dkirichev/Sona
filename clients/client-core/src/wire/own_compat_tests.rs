//! What our own devices tell each other between this build and v0.1.75, and later ones.

use serde::{Deserialize, Serialize};

use super::ChatPayload;
use crate::history::{CallLine, Delivered, OwnNews, OwnSetting, SetAt, Unlinked};

/// Our picture as v0.1.75 shipped it. **Frozen: it stands for the installed clients.**
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum ChatPayloadV0175 {
    SelfProfile { avatar: Option<String> },
}

fn news() -> OwnNews {
    OwnNews {
        set: vec![SetAt {
            set: OwnSetting::Pinned {
                of: "bob".into(),
                on: true,
            },
            at: 7,
            by: "ab".into(),
        }],
        ask: true,
        answer: true,
        calls: vec![CallLine {
            convo: "bob".into(),
            text: "📞 Call · 0:03".into(),
            at: 9,
        }],
        delivered: vec![Delivered {
            convo: "bob".into(),
            ids: vec!["m".into()],
        }],
        unlinked: Some(Unlinked {
            seq: 3,
            devices: vec!["tab".into()],
        }),
    }
}

/// v0.1.75 drops what is of a kind it does not know, which costs nothing else.
#[test]
fn a_v0_1_75_device_of_ours_does_not_read_the_news() {
    let wire = serde_json::to_string(&ChatPayload::SelfNews(news())).unwrap();
    assert_eq!(
        wire,
        concat!(
            r#"{"t":"self_news","set":[{"what":"pinned","of":"bob","on":true,"at":7,"by":"ab"}],"#,
            r#""ask":true,"calls":[{"convo":"bob","text":"📞 Call · 0:03","at":9}],"#,
            r#""delivered":[{"convo":"bob","ids":["m"]}],"answer":true,"#,
            r#""unlinked":{"seq":3,"devices":["tab"]}}"#
        )
    );
    assert!(serde_json::from_str::<ChatPayloadV0175>(&wire).is_err());
    let read = serde_json::from_str::<ChatPayload>(&wire).unwrap();
    assert!(matches!(read, ChatPayload::SelfNews(n) if n == news()));
}

/// Of what a later version adds, that part alone is passed over: another thing to set, another
/// kind of news.
#[test]
fn what_a_later_version_adds_is_passed_over() {
    let wire = r#"{"t":"self_news","mood":["fine"],"set":[
        {"what":"wallpaper","of":"bob","picture":"x","at":1,"by":"ab"},
        {"what":"pinned","of":"bob","on":true,"at":7,"by":"ab","why":"?"}]}"#;
    let Ok(ChatPayload::SelfNews(read)) = serde_json::from_str(wire) else {
        panic!("it does not read");
    };
    assert_eq!(read.set, news().set);
    assert!(!read.ask && read.calls.is_empty() && read.delivered.is_empty());
    assert!(read.unlinked.is_none());
}

/// Our picture goes both ways: v0.1.75 does not say when it was set, and does not mind being told.
#[test]
fn our_picture_reads_on_a_v0_1_75_device_and_its_here() {
    let ours = ChatPayload::SelfProfile {
        avatar: Some("p".into()),
        set: Some((7, "ab".into())),
    };
    let wire = serde_json::to_string(&ours).unwrap();
    let theirs = ChatPayloadV0175::SelfProfile {
        avatar: Some("p".into()),
    };
    assert_eq!(
        serde_json::from_str::<ChatPayloadV0175>(&wire).unwrap(),
        theirs
    );
    let wire = serde_json::to_string(&theirs).unwrap();
    let read = serde_json::from_str::<ChatPayload>(&wire).unwrap();
    assert!(matches!(
        read,
        ChatPayload::SelfProfile {
            avatar: Some(_),
            set: None
        }
    ));
}

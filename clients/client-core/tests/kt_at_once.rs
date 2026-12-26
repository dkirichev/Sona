//! What a call asks the key log about the people it is going to ring: everybody at once, and with
//! the answers asking one after the other would have given.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::Request;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use client_core::multidevice::RosterUpdate;
use client_core::{Client, History};
use crypto_core::create_account_with_username;
use server::{app, AppState};

/// The key log's reads on their way in.
#[derive(Default)]
struct Gate {
    /// Hold every read until this many different ones have come; then all of them go on.
    together: AtomicUsize,
    /// What was asked for meanwhile. (Not how often: a client that waits too long asks again.)
    asked: Mutex<HashSet<String>>,
    rosters: AtomicUsize,
    /// What the next roster read is answered with instead.
    instead: Mutex<Option<axum::body::Bytes>>,
    /// The last roster served.
    last: Mutex<axum::body::Bytes>,
}

async fn relay(gate: Arc<Gate>) -> Client {
    let router = app(AppState::default()).layer(axum::middleware::from_fn(
        move |req: Request, next: Next| {
            let gate = gate.clone();
            async move { serve(&gate, req, next).await }
        },
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router.into_make_service())
            .await
            .unwrap();
    });
    let base = format!("http://{addr}");
    let pinned = Client::fetch_kt_pubkey(&base, None).await.unwrap();
    Client::new(&base, format!("ws://{addr}/v1/ws"), &pinned)
}

async fn serve(gate: &Gate, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let (proof, roster) = (
        path.starts_with("/v1/kt/proof/"),
        path.starts_with("/v1/kt/roster/"),
    );
    let together = gate.together.load(Ordering::SeqCst);
    if together > 0 && (proof || roster) {
        gate.asked.lock().unwrap().insert(path);
        while gate.together.load(Ordering::SeqCst) > 0 {
            if gate.asked.lock().unwrap().len() >= together {
                gate.together.store(0, Ordering::SeqCst);
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    if !roster {
        return next.run(req).await;
    }
    gate.rosters.fetch_add(1, Ordering::SeqCst);
    let json = [(axum::http::header::CONTENT_TYPE, "application/json")];
    if let Some(older) = gate.instead.lock().unwrap().take() {
        return (json, older).into_response();
    }
    let answer = next.run(req).await;
    if !answer.status().is_success() {
        return answer;
    }
    let body = axum::body::to_bytes(answer.into_body(), usize::MAX)
        .await
        .unwrap();
    *gate.last.lock().unwrap() = body.clone();
    (json, body).into_response()
}

#[tokio::test]
async fn everybody_is_asked_about_at_once() {
    let gate = Arc::new(Gate::default());
    let client = relay(gate.clone()).await;
    let names: Vec<String> = ["alice", "bob", "carol"].map(String::from).to_vec();
    for name in &names {
        let (mut account, _) = create_account_with_username(name, "A-Password-123!").unwrap();
        client.register(&mut account, 5).await.unwrap();
    }
    // Every binding and every roster has to be on its way before the first answer is.
    gate.together.store(2 * names.len(), Ordering::SeqCst);
    let asked = client.fetch_accounts_devices(&names);
    let answers = tokio::time::timeout(Duration::from_secs(20), asked)
        .await
        .expect("asked one after the other");
    for (name, answer) in names.iter().zip(answers) {
        let (devices, update) = answer.unwrap();
        let (one_by_one, _) = client.fetch_account_devices(name).await.unwrap();
        assert_eq!(devices.primary_key, one_by_one.primary_key);
        assert_eq!(devices.devices.len(), 1);
        let mut history = History::new();
        history.apply_resolved(name, &devices, &update).unwrap();
    }
    // One nobody knows is that one's answer, not everybody's.
    let names = vec!["alice".to_string(), "nobody".to_string()];
    let answers = client.fetch_accounts_devices(&names).await;
    assert!(answers[0].is_ok() && answers[1].is_err());
}

/// The binding and the roster are asked for side by side, so the relay may have looked the roster
/// up before the log grew to the head the binding is proved against: a device linked in between
/// would be missing from what claims to be as new as that head.
#[tokio::test]
async fn a_roster_older_than_the_binding_is_asked_for_again() {
    let gate = Arc::new(Gate::default());
    let client = relay(gate.clone()).await;
    let password = "Alice-Password-123!";
    let (mut alice, _) = create_account_with_username("alice", password).unwrap();
    client.register(&mut alice, 5).await.unwrap();
    let mut history = History::new();
    let device = || {
        let (account, _) = create_account_with_username("alice", "Device-Password-99!").unwrap();
        client.create_link_request(&account)
    };
    let (first, second) = (device(), device());
    client
        .authorize_link(&alice, &mut history, &first, password)
        .await
        .unwrap();
    client.fetch_account_devices("alice").await.unwrap();
    let older = gate.last.lock().unwrap().clone();
    client
        .authorize_link(&alice, &mut history, &second, password)
        .await
        .unwrap();

    *gate.instead.lock().unwrap() = Some(older);
    let before = gate.rosters.load(Ordering::SeqCst);
    let names = ["alice".to_string()];
    let answer = client.fetch_accounts_devices(&names).await.remove(0);
    let (devices, update) = answer.unwrap();
    assert_eq!(gate.rosters.load(Ordering::SeqCst), before + 2);
    assert_eq!(devices.devices.len(), 3, "the second device is missing");
    assert!(matches!(update, RosterUpdate::Verified { .. }));
}

//! Whose sockets count together (`ws::Holder`).

use axum::http::HeaderMap;

use super::ws::{Holder, SocketKind, WsSlot};
use crate::state::{AppState, Config};

fn from(state: &AppState, address: &str) -> Holder {
    let mut headers = HeaderMap::new();
    headers.insert("x-real-ip", address.parse().unwrap());
    Holder::of(&headers, state).unwrap()
}

#[test]
fn an_address_has_its_sockets_and_an_ipv6_network_a_wide_limit_of_its_own() {
    let state = AppState::new(Config {
        max_ws_per_client: 2,
        ..Config::default()
    });
    let claim = |address: &str| WsSlot::claim(&state, &from(&state, address), SocketKind::Delivery);
    // Two people at one office: neither takes the other's.
    let (one, two) = ("2001:db8:1:2::1", "2001:db8:1:2::2");
    let held = [claim(one), claim(one), claim(two), claim(two)];
    assert!(held.iter().all(Option::is_some));
    assert!(claim(one).is_none(), "an address has two");
    // A network that keeps taking new addresses comes to an end; the next one is not touched.
    let more: Vec<_> = (3..100)
        .map(|n| claim(&format!("2001:db8:1:2::{n:x}")))
        .collect();
    assert_eq!(more.iter().flatten().count(), 32 - 4);
    assert!(claim("2001:db8:1:3::1").is_some());
    // What is let go is free again, for the address and for the network.
    drop(held);
    assert!(claim(one).is_some());
    drop(more);
    assert!(state.lock_inner().ws_count.is_empty());
}

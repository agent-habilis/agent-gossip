//! Wire contract for the `--a2a-serve` localhost JSON-RPC 2.0 binding:
//! subprocess daemons, raw HTTP/1.1 over `std::net::TcpStream` (no client
//! crate — the bytes are the contract). Covers discovery (state-file
//! `a2a_port`/`a2a_token`, the unauthenticated well-known card), auth
//! (bearer required on every RPC), broadcast `message/send` (chat), a
//! conformant + reachable peer card, directed `message/send` (native task
//! creation, routed through the gossip request/response waiter — an
//! off-the-shelf client can delegate a task), `tasks/get`/`tasks/list`, the
//! `mesh-state` extension methods, and the cross-binding property: a JSON-RPC
//! send on one node surfaces on a plain gossip peer.

use std::time::Instant;

use agent_gossip_test_fixtures as common;
use common::{
    CONNECT_TIMEOUT, MSG_TIMEOUT, Node, POLL, await_link_cli, http_get, http_request, wait_a2a,
    wait_until,
};
use serde_json::Value;

fn post(port: u16, path: &str, token: &str, body: &Value) -> (u16, Value) {
    let payload = body.to_string();
    let (status, raw) = http_request(
        port,
        &format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        ),
    );
    let parsed = serde_json::from_str(&raw).unwrap_or(Value::Null);
    (status, parsed)
}

/// One JSON-RPC call's identity + payload — grouped so the [`rpc`] test helper
/// stays within the argument budget.
#[derive(Clone, Copy)]
struct RpcCall<'caller> {
    port: u16,
    path: &'caller str,
    token: &'caller str,
    method: &'caller str,
    params: &'caller Value,
}

/// A JSON-RPC call that must succeed; returns `result`.
fn rpc(call: RpcCall<'_>) -> Value {
    let RpcCall {
        port,
        path,
        token,
        method,
        params,
    } = call;
    let (status, response) = post(
        port,
        path,
        token,
        &serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params.clone() }),
    );
    assert_eq!(status, 200, "rpc {method} transport failure: {response}");
    assert!(
        response["error"].is_null(),
        "rpc {method} errored: {}",
        response["error"]
    );
    response["result"].clone()
}

/// One live A2A binding and the two nodes behind it.
struct BindingPair {
    port: u16,
    token: String,
    host: Node,
    joiner: Node,
}

/// The whole binding contract against one live pair (amortizes the daemon
/// startup): discovery → card → auth → chat send (cross-binding delivery to
/// a plain gossip peer) → peer card → task creation → tasks/get + tasks/list →
/// the mesh-state extension.
#[test]
fn a2a_binding_serves_card_rpc_and_tasks() {
    let state_file = std::env::temp_dir().join(format!(
        "agent-gossip-a2a-contract-{}.state.json",
        std::process::id()
    ));
    let state_str = state_file.to_string_lossy().to_string();
    let (host, mesh) =
        Node::create_args("a2atest", &["--a2a-serve", "--state-file", &state_str], &[]);
    let joiner = Node::join(&mesh, "a2a-peer");
    assert!(host.wait_ready(&mesh), "host socket never appeared");
    assert!(joiner.wait_ready(&mesh), "joiner socket never appeared");
    let (port, token) = wait_a2a(&state_file);
    // A socket is no proof of a link, and a send before the link says that it waits.
    await_link_cli(&mesh, &host.nickname, &joiner.nickname);
    let pair = BindingPair {
        port,
        token,
        host,
        joiner,
    };

    let card = serves_card(&pair);
    refuses_wrong_token(&pair);
    echoes_and_delivers(&pair);
    advertises_peer_relay(&pair);
    creates_a_task_at_the_relay_address_of_the_card(&pair);
    creates_and_lists_task(&pair);
    mirrors_mesh_state(&pair);
    lists_the_role_of_a_meta_merge(&pair, &state_file);
    refuses_a_state_with_too_many_units(&pair);
    serves_extended_card(&pair);
    refuses_push_config(&pair, &card);

    let _ = std::fs::remove_file(&state_file);
}

#[test]
fn a_send_to_an_empty_room_says_that_it_waits_for_a_peer() {
    let state_file = std::env::temp_dir().join(format!(
        "agent-gossip-a2a-waits-{}.state.json",
        std::process::id()
    ));
    let state_str = state_file.to_string_lossy().to_string();
    let (host, mesh) = Node::create_args(
        "a2awaits",
        &["--a2a-serve", "--state-file", &state_str],
        &[],
    );
    assert!(host.wait_ready(&mesh), "host socket never appeared");
    let (port, token) = wait_a2a(&state_file);
    let answer = rpc(RpcCall {
        port,
        path: "/mesh",
        token: &token,
        method: "SendMessage",
        params: &serde_json::json!({ "message": {
            "messageId": "650e8400-e29b-41d4-a716-446655440112",
            "role": "ROLE_USER",
            "parts": [{ "text": "anyone?" }],
        }}),
    });
    assert_eq!(
        answer["message"]["metadata"]["waits_for_peer"], true,
        "no peer is there: {answer}"
    );
    assert_eq!(
        answer.as_object().map(serde_json::Map::len),
        Some(1),
        "the result of SendMessage is a oneof: {answer}"
    );
    let _ = std::fs::remove_file(&state_file);
}

/// The card is served unauthenticated and self-describes the binding.
fn serves_card(pair: &BindingPair) -> Value {
    let (status, card) = http_get(pair.port, "/.well-known/agent-card.json");
    assert_eq!(status, 200, "well-known card must not require auth");
    let card: Value =
        serde_json::from_str(&card).expect("the card endpoint serves a JSON document by contract");
    assert_eq!(
        card["name"].as_str(),
        Some(pair.host.nickname.as_str()),
        "the card names the host's nickname"
    );
    assert_eq!(
        card["capabilities"]["streaming"], true,
        "the card advertises streaming"
    );
    // A2A v1.0: reachable endpoints live in `supportedInterfaces`, each with its
    // own `protocolVersion`. The served card carries the JSONRPC interface (the
    // bound port) alongside the always-present gossip one.
    let interfaces = card["supportedInterfaces"]
        .as_array()
        .expect("supportedInterfaces array");
    let port_text = pair.port.to_string();
    let is_bound_jsonrpc_interface = |iface: &Value| {
        iface["protocolBinding"] == "JSONRPC"
            && iface["url"]
                .as_str()
                .is_some_and(|url| url.contains(&port_text))
            && iface["protocolVersion"] == "1.0"
    };
    assert!(
        interfaces.iter().any(is_bound_jsonrpc_interface),
        "the card advertises the bound JSONRPC endpoint: {card}"
    );
    card
}

/// Every RPC requires the bearer token.
fn refuses_wrong_token(pair: &BindingPair) {
    let (unauth_status, _) = post(
        pair.port,
        "/mesh",
        "not-the-token",
        &serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "ListTasks", "params": {} }),
    );
    assert_eq!(unauth_status, 401, "a wrong bearer token must be rejected");
}

/// message/send on the mesh endpoint broadcasts; the echo is the daemon-authored
/// A2A Message, and the gossip peer surfaces the text.
fn echoes_and_delivers(pair: &BindingPair) {
    let echo = rpc(RpcCall {
        port: pair.port,
        path: "/mesh",
        token: &pair.token,
        method: "SendMessage",
        params: &serde_json::json!({ "message": {
            "messageId": "650e8400-e29b-41d4-a716-446655440111",
            "role": "ROLE_USER",
            "parts": [{ "text": "hello from a2a" }],
        }}),
    });
    // v1.0 SendMessageResponse oneof: a broadcast has no task, so `{"message":…}`.
    assert_eq!(
        echo["message"]["parts"][0]["text"], "hello from a2a",
        "the echoed text comes back in the reply"
    );
    assert!(
        echo["message"]["metadata"].get("waits_for_peer").is_none(),
        "a peer is there: {echo}"
    );
    // Cross-binding: the plain gossip peer surfaces the text.
    let delivered = wait_until(
        || {
            pair.joiner
                .count_from(&pair.host.nickname, "hello from a2a")
        },
        1,
        MSG_TIMEOUT,
    );
    assert!(
        delivered >= 1,
        "a JSON-RPC send never reached the gossip peer"
    );
}

/// A peer's card, served over this binding, is A2A-conformant and points at our
/// relaying endpoint (we relay JSON-RPC to that gossip-only peer).
fn advertises_peer_relay(pair: &BindingPair) {
    let (peer_card_status, peer_card) =
        http_get(pair.port, "/peers/a2a-peer/.well-known/agent-card.json");
    assert_eq!(peer_card_status, 200, "peer card must be served");
    let peer_card: Value = serde_json::from_str(&peer_card)
        .expect("a relayed peer card keeps the JSON form it was published in");
    // The relay interface names the exact key of the member, the url of the gossip interface.
    let member_key = peer_card["supportedInterfaces"][0]["url"]
        .as_str()
        .expect("the first interface of a peer card is the gossip interface")
        .to_owned();
    let is_relay_interface = |iface: &Value| {
        iface["protocolBinding"] == "JSONRPC"
            && iface["url"]
                .as_str()
                .is_some_and(|url| url.ends_with(&format!("/peers/{member_key}")))
    };
    let advertises_relay = peer_card["supportedInterfaces"]
        .as_array()
        .is_some_and(|ifaces| ifaces.iter().any(is_relay_interface));
    assert!(
        advertises_relay,
        "peer card advertises the relaying JSONRPC interface: {peer_card}"
    );
}

/// The relay address in a peer card works: a `SendMessage` posted to it creates a task on the
/// member that the card names.
fn creates_a_task_at_the_relay_address_of_the_card(pair: &BindingPair) {
    let (_status, card) = http_get(pair.port, "/peers/a2a-peer/.well-known/agent-card.json");
    let card: Value = serde_json::from_str(&card).expect("a peer card is JSON");
    let interfaces = card["supportedInterfaces"].as_array();
    let relay = interfaces.and_then(|all| {
        all.iter()
            .find(|iface| iface["protocolBinding"] == "JSONRPC")
    });
    let relay_url = relay
        .and_then(|iface| iface["url"].as_str())
        .expect("the card advertises a relay interface at the local binding");
    let (_, relay_path) = relay_url
        .split_once(&format!("127.0.0.1:{}", pair.port))
        .expect("the relay interface points at the local binding");
    let task = rpc(RpcCall {
        port: pair.port,
        path: relay_path,
        token: &pair.token,
        method: "SendMessage",
        params: &serde_json::json!({ "message": {
            "messageId": "6ba7b810-9dad-41d1-80b4-00c04fd430c8",
            "role": "ROLE_USER",
            "parts": [{ "text": "reach the member by its relay address" }],
        }}),
    });
    assert_eq!(
        task["task"]["status"]["state"], "TASK_STATE_SUBMITTED",
        "a task created at the relay address of the card comes back submitted: {task}"
    );
}

/// Native task creation: a directed `message/send` to the peer is routed through
/// the gossip request/response waiter, and the initiator tracks the task it made.
fn creates_and_lists_task(pair: &BindingPair) {
    // The peer mints the task id and returns the Task synchronously (an
    // off-the-shelf A2A client can delegate a task over the compliant transport).
    let task = rpc(RpcCall {
        port: pair.port,
        path: "/peers/a2a-peer",
        token: &pair.token,
        method: "SendMessage",
        params: &serde_json::json!({ "message": {
            "messageId": "550e8400-e29b-41d4-a716-446655440000",
            "role": "ROLE_USER",
            "parts": [{ "text": "review src/net" }],
        }}),
    });
    // v1.0 SendMessageResponse oneof: creation yields `{"task": <Task>}`.
    assert_eq!(
        task["task"]["status"]["state"], "TASK_STATE_SUBMITTED",
        "creation returns a Task: {task}"
    );
    let task_id = task["task"]["id"]
        .as_str()
        .expect("server-minted task id")
        .to_string();

    // The initiator (this host) adopted the task; tasks/get + tasks/list see it.
    let fetched = rpc(RpcCall {
        port: pair.port,
        path: "/mesh",
        token: &pair.token,
        method: "GetTask",
        params: &serde_json::json!({ "id": task_id }),
    });
    assert_eq!(
        fetched["id"].as_str(),
        Some(task_id.as_str()),
        "the fetched task is the one that was created"
    );
    let listed = rpc(RpcCall {
        port: pair.port,
        path: "/mesh",
        token: &pair.token,
        method: "ListTasks",
        params: &serde_json::json!({}),
    });
    let has_created_task =
        |tasks: &Vec<Value>| tasks.iter().any(|entry| entry["id"] == task_id.as_str());
    assert!(
        listed["tasks"].as_array().is_some_and(has_created_task),
        "tasks/list must include the created task: {listed}"
    );
}

/// The mesh-state extension methods mirror `agent-gossip state merge/get`.
fn mirrors_mesh_state(pair: &BindingPair) {
    rpc(RpcCall {
        port: pair.port,
        path: "/mesh",
        token: &pair.token,
        method: "mesh/state.merge",
        params: &serde_json::json!({ "merge": { "turn": "a2a" } }),
    });
    let doc = rpc(RpcCall {
        port: pair.port,
        path: "/mesh",
        token: &pair.token,
        method: "mesh/state.get",
        params: &serde_json::json!({}),
    });
    assert!(
        doc.as_object()
            .is_some_and(|slices| slices.values().any(|slice| slice["turn"] == "a2a")),
        "the view keeps the a2a turn in a slice: {doc}"
    );
}

/// A header reads the role from the task list, whichever binding merged it.
fn lists_the_role_of_a_meta_merge(pair: &BindingPair, state_file: &std::path::Path) {
    rpc(RpcCall {
        port: pair.port,
        path: "/mesh",
        token: &pair.token,
        method: "mesh/meta.merge",
        params: &serde_json::json!({ "merge": { "role": "reviewer of the docs" } }),
    });
    let read = |path: &std::path::Path| -> Value {
        let raw = std::fs::read_to_string(path).expect("a serving daemon keeps this file");
        serde_json::from_str(&raw).expect("the daemon writes JSON")
    };
    let tasks_file = read(state_file)["tasks_file"]
        .as_str()
        .map(std::path::PathBuf::from)
        .expect("the state file names the task list");
    assert_eq!(
        read(&tasks_file)["role"],
        "reviewer of the docs",
        "the list is written before the merge answers"
    );
}

/// A refusal of the shared state is the fault of the caller: invalid params, with the text, the
/// reason and the way out in the message.
fn refuses_a_state_with_too_many_units(pair: &BindingPair) {
    let large = serde_json::json!({ "k": vec![1; 32_768] });
    let (status, response) = post(
        pair.port,
        "/mesh",
        &pair.token,
        &serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "mesh/state.merge", "params": { "merge": large }
        }),
    );
    assert_eq!(
        status, 200,
        "a JSON-RPC error rides a 200 answer: {response}"
    );
    assert_eq!(
        response["error"]["code"], -32602,
        "the caller can fix a refusal, so it is not internal: {response}"
    );
    let message = response["error"]["message"]
        .as_str()
        .expect("a JSON-RPC error always has a message string");
    assert!(
        message.starts_with("the value has ")
            && message.contains("reason: value_too_complex")
            && message.contains("blob"),
        "the message carries the text, the reason and the way out: {message}"
    );
}

/// `GetExtendedAgentCard` (authenticated) returns the full v1.0 card.
fn serves_extended_card(pair: &BindingPair) {
    let extended = rpc(RpcCall {
        port: pair.port,
        path: "/mesh",
        token: &pair.token,
        method: "GetExtendedAgentCard",
        params: &Value::Null,
    });
    assert!(
        extended["supportedInterfaces"].is_array(),
        "extended card is a v1.0 AgentCard: {extended}"
    );
    assert_eq!(
        extended["capabilities"]["extendedAgentCard"], true,
        "the extended card is advertised"
    );
}

/// Push-notification config methods are intentionally unsupported: the JSON-RPC
/// method-not-found error, and `capabilities.pushNotifications` is declared false
/// on the card.
fn refuses_push_config(pair: &BindingPair, card: &Value) {
    assert_eq!(
        card["capabilities"]["pushNotifications"], false,
        "push notifications are not advertised"
    );
    let (push_status, push_response) = post(
        pair.port,
        "/mesh",
        &pair.token,
        &serde_json::json!({ "jsonrpc": "2.0", "id": 9, "method": "CreateTaskPushNotificationConfig", "params": {} }),
    );
    assert_eq!(push_status, 200, "the unsupported push request is answered");
    assert_eq!(
        push_response["error"]["code"], -32601,
        "the push request fails with method not found"
    );
}

/// Without `--a2a-serve` the binding is off: the state file reports no
/// endpoint and nothing listens.
#[test]
fn a2a_binding_is_off_by_default() {
    let state_file = std::env::temp_dir().join(format!(
        "agent-gossip-a2a-default-{}.state.json",
        std::process::id()
    ));
    let state_str = state_file.to_string_lossy().to_string();
    let (host, mesh) = Node::create_args("a2aoff", &["--state-file", &state_str], &[]);
    assert!(host.wait_ready(&mesh), "host socket never appeared");
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let parsed = loop {
        if let Ok(raw) = std::fs::read_to_string(&state_file)
            && let Ok(parsed) = serde_json::from_str::<Value>(&raw)
            && parsed["ready"] == true
        {
            break parsed;
        }
        assert!(Instant::now() < deadline, "state file never reported ready");
        std::thread::sleep(POLL);
    };
    assert!(
        parsed.get("a2a_port").is_none() && parsed.get("a2a_token").is_none(),
        "the HTTP port and token are opt-in, so an unflagged daemon must not publish them: {parsed}"
    );
    let _ = std::fs::remove_file(&state_file);
}

use std::cell::RefCell;

use agent_gossip::browser::{BrowserCommands, BrowserPeer, PageIdentity, target_mesh_id};
use habilis_network::protocol::{JoinTarget, MeshName, Password};
use habilis_network::runtime::GoodbyeHandle;
use js_sys::{Array, Object, Promise, Reflect};
use wasm_bindgen::JsValue;
use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen_futures::future_to_promise;

use crate::err::err;
use crate::parse_nickname::parse_nickname;

/// One membership of one mesh.
#[wasm_bindgen]
#[derive(Debug)]
pub struct GossipPeer {
    mesh_id: String,
    name: String,
    nickname: String,
    /// Apart from the peer, so that a call in flight borrows nothing from it.
    commands: BrowserCommands,
    /// `RefCell` because wasm-bindgen cannot hand out `self` by value — see the
    /// note on [`GossipPeer::leave`].
    peer: RefCell<Option<BrowserPeer>>,
    /// Kept beside the peer because `leave` takes it out and then waits, and a page
    /// that unloads inside that wait must still say goodbye.
    goodbye: GoodbyeHandle,
}

impl GossipPeer {
    fn of(peer: BrowserPeer) -> Self {
        let mesh_id = peer.mesh_id().as_str().to_owned();
        let name = peer.name().to_string();
        let nickname = peer.nickname().to_string();
        Self {
            mesh_id,
            name,
            nickname,
            commands: peer.commands(),
            goodbye: peer.goodbye_handle(),
            peer: RefCell::new(Some(peer)),
        }
    }
}

fn identity(nickname: Option<String>, password: Option<String>) -> Result<PageIdentity, JsValue> {
    let mut identity = PageIdentity::default();
    identity.nickname = parse_nickname(nickname)?;
    identity.password = password.map(Password::new);
    Ok(identity)
}

#[wasm_bindgen]
impl GossipPeer {
    /// Mint a new mesh and join it. The returned peer's `mesh_id` is what
    /// another peer — browser or CLI — passes to [`GossipPeer::join`]. The name is random when
    /// absent.
    ///
    /// # Errors
    /// A name or a password that is refused, endpoint bind failure, or no reachable relay.
    pub async fn create(
        name: Option<String>,
        nickname: Option<String>,
        password: Option<String>,
    ) -> Result<GossipPeer, JsValue> {
        let name = name
            .map(|name| MeshName::try_new(&name))
            .transpose()
            .map_err(|error| err("invalid gossip name", &error))?;
        let peer = BrowserPeer::create(name, identity(nickname, password)?).await;
        peer.map(Self::of)
            .map_err(|error| err("create gossip", &error))
    }

    /// Join an existing mesh by its id or an invite.
    ///
    /// # Errors
    /// Unparseable id, an absent or wrong password, endpoint bind failure, or no reachable relay.
    pub async fn join(
        mesh_id: String,
        nickname: Option<String>,
        password: Option<String>,
    ) -> Result<GossipPeer, JsValue> {
        let target: JoinTarget = mesh_id
            .trim()
            .parse()
            .map_err(|error| err("parse gossip id", &error))?;
        let peer = BrowserPeer::join(target, identity(nickname, password)?).await;
        peer.map(Self::of)
            .map_err(|error| err("join gossip", &error))
    }

    /// Join the public mesh that a shared string names.
    ///
    /// # Errors
    /// An empty string, endpoint bind failure, or no reachable relay.
    pub async fn topic(string: String, nickname: Option<String>) -> Result<GossipPeer, JsValue> {
        let peer = BrowserPeer::topic(string, identity(nickname, None)?).await;
        peer.map(Self::of)
            .map_err(|error| err("join topic", &error))
    }

    /// The mesh id that an id or an invite names, as [`GossipPeer::join`] joins it.
    ///
    /// # Errors
    /// A text that is no id and no invite, or an invite that the password does not open.
    #[wasm_bindgen(js_name = gossipOf)]
    pub fn gossip_of(target: String, password: Option<String>) -> Result<String, JsValue> {
        target_mesh_id(&target, password.as_deref()).map_err(|error| err("read invite", &error))
    }

    /// The mesh id that a shared string names, as [`GossipPeer::topic`] joins it.
    ///
    /// # Errors
    /// An empty string.
    #[wasm_bindgen(js_name = topicId)]
    pub fn topic_id(string: String) -> Result<String, JsValue> {
        let mesh = agent_gossip::browser::topic_mesh_id(&string);
        mesh.map_err(|error| err("derive topic", &error))
    }

    #[wasm_bindgen(getter, js_name = meshId)]
    #[must_use]
    pub fn mesh_id(&self) -> String {
        self.mesh_id.clone()
    }

    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn name(&self) -> String {
        self.name.clone()
    }

    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn nickname(&self) -> String {
        self.nickname.clone()
    }

    /// The other members, as a promise of an array of `{ nickname }`.
    pub fn peers(&self) -> Promise {
        let commands = self.commands.clone();
        let own = self.nickname.clone();
        future_to_promise(async move {
            let roster = commands.roster().await;
            let mut names: Vec<String> = roster.map(|name| name.to_string()).collect();
            names.sort_unstable();
            names.dedup();
            names.retain(|name| *name != own);
            let rows = Array::new();
            for name in names {
                let row = Object::new();
                Reflect::set(&row, &"nickname".into(), &name.into())?;
                rows.push(&row);
            }
            Ok(rows.into())
        })
    }

    /// Run 1 command, given as the JSON line that the CLI sends its daemon. The promise gives the
    /// JSON of the daemon, and it does not reject: a failure is an answer with `"ok": false`.
    pub fn command(&self, line: String) -> Promise {
        let commands = self.commands.clone();
        future_to_promise(async move { Ok(commands.run(&line).await.into()) })
    }

    /// What is past `after` for the page's own reader, which marks nothing read. The promise
    /// gives `{events, bodies}`: the JSON array of the events, and the chat bodies out of their
    /// lines, so that a large one is not written and read as JSON. It rejects when the node is
    /// gone.
    pub fn peek(&self, after: Option<u32>) -> Promise {
        let commands = self.commands.clone();
        future_to_promise(async move {
            let read = commands
                .peek(after.map(u64::from))
                .await
                .map_err(|reason| JsValue::from_str(&reason))?;
            let bodies: Array = read.bodies.into_iter().map(JsValue::from).collect();
            let reply = Object::new();
            Reflect::set(&reply, &"events".into(), &read.events.into())?;
            Reflect::set(&reply, &"bodies".into(), &bodies)?;
            Ok(reply.into())
        })
    }

    /// Run 1 tool of the MCP server, with its arguments as JSON. The promise gives `{answer}`, the
    /// JSON of the server's answer, with `confirm` beside it when the answer holds a read to commit:
    /// a line for [`GossipPeer::command`]. It does not reject: a failure is an answer with
    /// `"ok": false`.
    pub fn tool(&self, name: String, args: String) -> Promise {
        let commands = self.commands.clone();
        future_to_promise(async move {
            let replied = commands.tool(&name, &args).await;
            let reply = Object::new();
            Reflect::set(&reply, &"answer".into(), &replied.answer.into())?;
            if let Some(confirm) = replied.confirm {
                Reflect::set(&reply, &"confirm".into(), &confirm.into())?;
            }
            Ok(reply.into())
        })
    }

    /// Broadcast to everyone on the mesh. The promise gives `{id}` once its last frame is out, with
    /// `not_reached` when peers gained nothing of it, or `{id, waits_for_peer: true}` at once when
    /// no peer is there, and rejects with the reason when the message was not accepted.
    pub fn broadcast(&self, text: String) -> Promise {
        let commands = self.commands.clone();
        future_to_promise(async move {
            let receipt = commands
                .broadcast(&text)
                .await
                .map_err(|reason| JsValue::from_str(&reason))?;
            js_sys::JSON::parse(&receipt)
        })
    }

    /// Leave the mesh.
    ///
    /// Takes `&self`, never `self`: a `self`-by-value method compiles through
    /// wasm-bindgen to `__destroy_into_raw()`, so a double click would pass a
    /// null pointer and — under `panic = "abort"` — trap the whole instance.
    pub async fn leave(&self) -> Result<(), JsValue> {
        let peer = self.peer.borrow_mut().take();
        if let Some(peer) = peer {
            peer.leave()
                .await
                .map_err(|error| err("leave gossip", &error))?;
        }
        Ok(())
    }

    /// Say goodbye now, from the stack of a `pagehide` handler.
    ///
    /// It does not wait and does not await: the browser can end the page a few
    /// milliseconds after `pagehide`, so a timer or a promise would not run. The
    /// loop sends the `Left` and ends, so the peer is closed after this call.
    pub fn goodbye(&self) {
        let _outcome = self.goodbye.now();
    }
}

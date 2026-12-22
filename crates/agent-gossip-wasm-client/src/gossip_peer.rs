use std::cell::RefCell;

use habilis_network::protocol::{
    DirectorySelection, JoinTarget, LookupOpts, MeshConfig, MeshName, TransportPolicy,
};
use habilis_network::runtime::{CreateParams, GoodbyeHandle, JoinParams, Node};
use wasm_bindgen::JsValue;
use wasm_bindgen::prelude::wasm_bindgen;

use crate::err::err;
use crate::gossip_driver::{GossipDriver, Inbox};
use crate::parse_nickname::parse_nickname;
use crate::spawn_peer::spawn_peer;

/// One membership of one mesh.
#[wasm_bindgen]
#[derive(Debug)]
pub struct GossipPeer {
    pub(crate) mesh_id: String,
    pub(crate) name: String,
    pub(crate) nickname: String,
    pub(crate) inbox: Inbox,
    /// `RefCell` because wasm-bindgen cannot hand out `self` by value — see the
    /// note on [`GossipPeer::leave`].
    pub(crate) node: RefCell<Option<Node<GossipDriver>>>,
    /// Kept beside the node because `leave` takes the node out and then waits, and a page
    /// that unloads inside that wait must still say goodbye.
    pub(crate) goodbye: GoodbyeHandle,
}

#[wasm_bindgen]
impl GossipPeer {
    /// Mint a new mesh and join it. The returned peer's `mesh_id` is what
    /// another peer — browser or CLI — passes to [`GossipPeer::join`].
    ///
    /// # Errors
    /// Endpoint bind failure, or no reachable relay.
    pub async fn create(nickname: Option<String>) -> Result<GossipPeer, JsValue> {
        // The relay ladder is the load-bearing leg: it is the only one a tab
        // has, and the rendezvous homes on it.
        let config = MeshConfig::new(
            LookupOpts::public_preset(),
            None,
            None,
            TransportPolicy::default().relay_transport(true),
        );
        let resolved = CreateParams::new(
            MeshName::random(),
            parse_nickname(nickname)?,
            config,
            DirectorySelection::Unset,
        )
        .resolve()
        .map_err(|error| err("resolve create params", &error))?;
        spawn_peer(resolved).await
    }

    /// Join an existing mesh by its id.
    ///
    /// # Errors
    /// Unparseable id, endpoint bind failure, or no reachable relay.
    pub async fn join(mesh_id: String, nickname: Option<String>) -> Result<GossipPeer, JsValue> {
        let target: JoinTarget = mesh_id
            .trim()
            .parse()
            .map_err(|error| err("parse gossip id", &error))?;
        let resolved = JoinParams::new(target, parse_nickname(nickname)?, None)
            .resolve()
            .map_err(|error| err("resolve join params", &error))?;
        spawn_peer(resolved).await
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

    /// The roster as a JSON array of `{ nickname }`, self excluded — a tab is
    /// never on its own roster, and listing itself would double-count.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn peers(&self) -> String {
        self.inbox.peers_json()
    }

    /// Messages with `seq` greater than `after`, as a JSON array.
    ///
    /// Polled rather than pushed: a callback into JS from the event loop would
    /// have to cross the wasm boundary on the receive path, and the page already
    /// samples on a timer for the roster.
    #[must_use]
    pub fn messages(&self, after: u32) -> String {
        self.inbox.messages_json(after)
    }

    /// Broadcast to everyone on the mesh.
    ///
    /// # Errors
    /// The event loop has stopped.
    pub async fn broadcast(&self, text: String) -> Result<(), JsValue> {
        // The sender is taken and the borrow dropped *before* the await. Holding
        // a `RefCell` borrow across one would panic on any re-entrant call from
        // JS, which is ordinary here: two clicks, or a send while polling.
        let sender = {
            let node = self.node.borrow();
            let node = node
                .as_ref()
                .ok_or_else(|| JsValue::from_str("peer has left"))?;
            node.sender()
        };
        sender
            .send(text)
            .await
            .map_err(|_| JsValue::from_str("the gossip event loop has stopped"))
    }

    /// Leave the mesh.
    ///
    /// Takes `&self`, never `self`: a `self`-by-value method compiles through
    /// wasm-bindgen to `__destroy_into_raw()`, so a double click would pass a
    /// null pointer and — under `panic = "abort"` — trap the whole instance.
    pub async fn leave(&self) -> Result<(), JsValue> {
        let node = self.node.borrow_mut().take();
        if let Some(node) = node {
            node.leave()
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

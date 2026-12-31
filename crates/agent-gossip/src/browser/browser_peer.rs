use habilis_network::protocol::{
    DirectorySelection, JoinTarget, LookupOpts, MeshConfig, MeshId, MeshName, Nickname,
};
use habilis_network::runtime::{
    CreateParams, GoodbyeHandle, JoinParams, Node, Resolved, SetupParams, setup_mesh,
};
use habilis_network::util::tuning::MAX_CONNECTIONS;

use super::browser_commands::BrowserCommands;
use super::browser_error::BrowserError;
use super::page_identity::PageIdentity;
use crate::a2a::a2a_app::{A2aApp, SurfacedIo};
use crate::a2a::session_request::SessionRequest;
use crate::emission::Output;
use crate::{not_blank_password, policy, topic};

/// One membership of one mesh, in a page.
#[derive(Debug)]
pub struct BrowserPeer {
    node: Node<A2aApp>,
}

impl BrowserPeer {
    /// Mint a mesh and join it. The name is random when absent.
    ///
    /// # Errors
    /// The setup of the endpoint fails, or no relay answers.
    pub async fn create(
        name: Option<MeshName>,
        identity: PageIdentity,
    ) -> Result<Self, BrowserError> {
        let lookups = LookupOpts::public_preset();
        let transport = policy::app_policy(true);
        let config = MeshConfig::new(lookups, None, None, transport);
        Self::create_with(config, name, identity).await
    }

    /// [`Self::create`] with the lookups and the transports of the mesh given. A test gives a
    /// loopback config, which needs no relay.
    ///
    /// # Errors
    /// The setup of the endpoint fails.
    pub async fn create_with(
        config: MeshConfig,
        name: Option<MeshName>,
        identity: PageIdentity,
    ) -> Result<Self, BrowserError> {
        let PageIdentity { nickname, password } = identity;
        let password = password
            .map(not_blank_password)
            .transpose()
            .map_err(BrowserError::Refused)?;
        let params = CreateParams::new(
            name.unwrap_or_else(MeshName::random),
            nickname,
            config,
            DirectorySelection::Unset,
        )
        .password(password);
        let resolved = params
            .resolve()
            .map_err(|error| BrowserError::Refused(error.into()))?;
        Self::spawn(resolved).await
    }

    /// Join the mesh of an id or an invite.
    ///
    /// # Errors
    /// The password is absent or wrong, the setup of the endpoint fails, or no relay answers.
    pub async fn join(target: JoinTarget, identity: PageIdentity) -> Result<Self, BrowserError> {
        let PageIdentity { nickname, password } = identity;
        let password = password
            .map(not_blank_password)
            .transpose()
            .map_err(BrowserError::Refused)?;
        let resolved = JoinParams::new(target, nickname, password)
            .resolve()
            .map_err(|error| BrowserError::Refused(error.into()))?;
        Self::spawn(resolved).await
    }

    /// Join the mesh that a shared string names. A topic takes no password.
    ///
    /// # Errors
    /// The string is empty, a password is given, the setup of the endpoint fails, or no relay
    /// answers.
    pub async fn topic(string: String, identity: PageIdentity) -> Result<Self, BrowserError> {
        let PageIdentity { nickname, password } = identity;
        if password.is_some() {
            return Err(BrowserError::Refused(anyhow::anyhow!(
                "a topic takes no password"
            )));
        }
        let resolved = topic::resolve_topic(string, nickname).map_err(BrowserError::Refused)?;
        Self::spawn(resolved).await
    }

    async fn spawn(resolved: Resolved) -> Result<Self, BrowserError> {
        let Resolved { kind, author, .. } = resolved;
        crate::register_client_identity();
        // A silent stream with a tap: the ring, with its caps, is the only sink.
        let io = SurfacedIo::new(Output::silent());
        let params = SetupParams::new(author, io.sink()).max_connections(MAX_CONNECTIONS);
        let config = setup_mesh(kind, params)
            .await
            .map_err(|error| BrowserError::Setup(error.into()))?;
        let node = Node::spawn(config, A2aApp::new_with_io(io), None);
        node.sender()
            .try_send(SessionRequest::Wake(node.sender()))
            .map_err(|_| {
                BrowserError::Setup(anyhow::anyhow!("the loop of a new node takes no request"))
            })?;
        Ok(Self { node })
    }

    /// The id that another peer joins with.
    #[must_use]
    pub fn mesh_id(&self) -> &MeshId {
        self.node.mesh_id()
    }

    /// The name of the mesh.
    #[must_use]
    pub fn name(&self) -> &MeshName {
        self.node.name()
    }

    /// The nickname of this peer.
    #[must_use]
    pub fn nickname(&self) -> &Nickname {
        self.node.nickname()
    }

    /// A handle that sends commands. It borrows nothing from the peer, so a page can leave while a
    /// command waits.
    #[must_use]
    pub fn commands(&self) -> BrowserCommands {
        let mesh = self.node.mesh_id().clone();
        BrowserCommands::new(self.node.sender(), self.node.name().clone(), mesh)
    }

    /// A handle that says goodbye at once, from the stack of a `pagehide` handler.
    #[must_use]
    pub fn goodbye_handle(&self) -> GoodbyeHandle {
        self.node.goodbye_handle()
    }

    /// Say goodbye, and wait until the node is closed.
    ///
    /// # Errors
    /// The loop failed, or did not end in time.
    pub async fn leave(self) -> Result<(), BrowserError> {
        self.node
            .leave()
            .await
            .map_err(|error| BrowserError::Leave(error.into()))
    }
}

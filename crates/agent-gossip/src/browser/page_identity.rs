use habilis_network::protocol::{Nickname, Password};

/// What a page says about itself. Each field that it leaves out gets the default of the CLI.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct PageIdentity {
    /// A random `word-word` nickname when absent.
    pub nickname: Option<Nickname>,
    /// The password of the mesh, when it has one.
    pub password: Option<Password>,
}

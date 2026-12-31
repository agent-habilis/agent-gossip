/// The host as `hostname -s` prints it: the domain adds nothing a peer on a laptop needs.
pub(crate) fn short() -> Option<String> {
    let uname = rustix::system::uname();
    let full = uname.nodename().to_string_lossy();
    let short = full.split('.').next().unwrap_or_default();
    (!short.is_empty()).then(|| short.to_owned())
}

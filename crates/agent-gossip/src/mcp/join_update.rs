use tokio::task::JoinHandle;

use crate::update_check::UpdateNotice;

/// The notice of a version check that started beside a join. A join that
/// failed abandons the check, so an error returns at once instead of waiting
/// for the 1.5 s the check may take.
pub(crate) async fn join_update(
    check: JoinHandle<Option<UpdateNotice>>,
    joined: bool,
) -> Option<UpdateNotice> {
    if !joined {
        check.abort();
        return None;
    }
    check.await.ok().flatten()
}

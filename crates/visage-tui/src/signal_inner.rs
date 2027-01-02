use std::cell::RefCell;

use crate::signal_id::SignalId;

#[derive(Clone)]
pub(crate) struct SignalInner<T> {
    pub(crate) id: SignalId,
    pub(crate) value: RefCell<T>,
}

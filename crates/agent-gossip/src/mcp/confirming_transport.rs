use std::sync::Arc;

use futures_util::future::Either;
use rmcp::RoleServer;
use rmcp::model::JsonRpcMessage;
use rmcp::service::{RxJsonRpcMessage, TxJsonRpcMessage};
use rmcp::transport::Transport;

use super::pull_confirms::PullConfirms;

/// A transport that confirms a pull once the answer that carries its messages is written.
pub(crate) struct ConfirmingTransport<T> {
    inner: T,
    pulls: Arc<PullConfirms>,
}

impl<T> ConfirmingTransport<T> {
    pub(crate) fn new(inner: T, pulls: Arc<PullConfirms>) -> Self {
        Self { inner, pulls }
    }
}

impl<T: Transport<RoleServer>> Transport<RoleServer> for ConfirmingTransport<T> {
    type Error = T::Error;

    fn send(
        &mut self,
        item: TxJsonRpcMessage<RoleServer>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let pull = match &item {
            JsonRpcMessage::Response(response) => self.pulls.take(&response.id),
            JsonRpcMessage::Request(_)
            | JsonRpcMessage::Notification(_)
            | JsonRpcMessage::Error(_) => None,
        };
        let write = self.inner.send(item);
        let Some(pull) = pull else {
            return Either::Left(write);
        };
        let pulls = Arc::clone(&self.pulls);
        Either::Right(async move { pulls.confirm_after(pull, write).await })
    }

    fn receive(&mut self) -> impl Future<Output = Option<RxJsonRpcMessage<RoleServer>>> + Send {
        self.inner.receive()
    }

    fn close(&mut self) -> impl Future<Output = Result<(), Self::Error>> + Send {
        self.inner.close()
    }
}

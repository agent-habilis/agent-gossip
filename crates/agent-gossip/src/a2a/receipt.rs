use habilis_network::embed::{EventLoopState, HandlerCtx};
use habilis_network::protocol::{AuthorKey, MessageBody, MessageKind};
use serde::{Deserialize, Serialize};

use crate::a2a::a2a_app::A2aApp;
use crate::a2a::broadcast_params::{
    DirectedRpcParams, FailureLog, seal_directed, send_directed_rpc,
};
use crate::a2a::role::Role;
use crate::a2a::wire;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReceiptState {
    Delivered,
    Read,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Receipt {
    #[serde(rename = "ref")]
    pub(crate) ref_id: String,
    pub(crate) state: ReceiptState,
}

/// Takes the handler context rather than a bare sender: the engine state does
/// not expose the mesh id or our nickname, and the frame needs both.
///
/// Fire-and-forget: a receipt never echoes, never retains, and never answers a
/// receipt, so a failure only costs the sender a proof and is only logged.
pub(crate) async fn send_receipt(
    state: &mut EventLoopState,
    context: &HandlerCtx<'_>,
    to: &AuthorKey,
    receipt: &Receipt,
) {
    if let Err(error) = send_sealed(state, context, to, receipt).await {
        tracing::debug!(target: "agent_gossip::a2a", %error, "receipt not sent");
    }
}

/// Send the `read` receipts that foreground reads owe: one for each directed frame they served
/// since the last call.
pub(crate) async fn send_read_receipts(
    app: &mut A2aApp,
    state: &mut EventLoopState,
    context: &HandlerCtx<'_>,
) {
    // Taken for an observer too, so that the list of the owed ones does not grow.
    let targets = app.surfaced.take_read_targets(&context.our_pubkey);
    if app.role() == Role::Observer {
        return;
    }
    for (to, ref_id) in targets {
        let receipt = Receipt {
            ref_id,
            state: ReceiptState::Read,
        };
        send_receipt(state, context, &to, &receipt).await;
    }
}

/// Sealed to the addressee and sent unicast only, so no third member learns
/// who got or read which frame.
async fn send_sealed(
    state: &mut EventLoopState,
    context: &HandlerCtx<'_>,
    to: &AuthorKey,
    receipt: &Receipt,
) -> anyhow::Result<()> {
    let plain = MessageBody::try_new(&serde_json::to_string(receipt)?)?;
    let body = seal_directed(state, to, &plain)?;
    let kind = MessageKind::App {
        tag: wire::app_tag(wire::RECEIPT),
        to: Some(*to),
        corr: None,
    };
    send_directed_rpc(
        DirectedRpcParams {
            mesh: context.mesh,
            author: context.author,
            kind,
            body,
            failure_log: FailureLog::Warn,
        },
        state,
        context.sender,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::{Receipt, ReceiptState};

    #[test]
    fn receipt_wire_shape_is_ref_and_snake_case_state() {
        let receipt = Receipt {
            ref_id: "abc".to_owned(),
            state: ReceiptState::Delivered,
        };
        assert_eq!(
            serde_json::to_string(&receipt).expect("a test value serializes to JSON"),
            r#"{"ref":"abc","state":"delivered"}"#,
            "a delivered receipt serializes its ref and state"
        );
        let read: Receipt = serde_json::from_str(r#"{"ref":"abc","state":"read"}"#)
            .expect("the JSON text comes from the test itself");
        assert_eq!(
            read.state,
            ReceiptState::Read,
            "a read receipt parses to the read state"
        );
    }
}

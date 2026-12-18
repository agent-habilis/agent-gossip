use habilis_network::protocol::MeshId;

/// The `--text` / `--task-id` / `--label` / `--approve` sugar `a2a call` turns into a params
/// object when `--params` is absent.
pub(crate) struct A2aCallSugar<'caller> {
    pub(crate) mesh: &'caller MeshId,
    pub(crate) text: Option<&'caller str>,
    pub(crate) task_id: Option<&'caller crate::a2a::TaskId>,
    pub(crate) label: Option<&'caller str>,
    /// Whether the follow-up approves the result in review, which closes the task.
    pub(crate) approve: bool,
}

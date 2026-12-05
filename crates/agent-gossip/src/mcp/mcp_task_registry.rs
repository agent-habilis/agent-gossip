use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::Arc;

use rmcp::model::{
    CallToolResult, CreateTaskResult, DetailedTask, ErrorData as McpError, GetTaskResult, Task,
    TaskPayload, TaskStatus,
};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

/// Bounded capacity for tracked MCP tasks (SEP-2663). When full, the oldest
/// terminal task is evicted; if all slots are still running, new task creation
/// is refused so memory stays bounded over year-long runs.
const MAX_TASKS: usize = 128;
const DEFAULT_POLL_INTERVAL_MS: u64 = 500;
const DEFAULT_TTL_MS: u64 = 600_000;

struct TaskEntry {
    detail: DetailedTask,
    handle: Option<JoinHandle<()>>,
}

struct RegistryInner {
    tasks: HashMap<String, TaskEntry>,
    order: VecDeque<String>,
}

pub(crate) struct McpTaskRegistry {
    inner: Arc<Mutex<RegistryInner>>,
}

impl McpTaskRegistry {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(RegistryInner {
                tasks: HashMap::new(),
                order: VecDeque::new(),
            })),
        }
    }

    pub(crate) async fn spawn<F>(&self, work: F) -> Result<CreateTaskResult, McpError>
    where
        F: Future<Output = Result<CallToolResult, McpError>> + Send + 'static,
    {
        let task_id = uuid::Uuid::new_v4().to_string();
        let now = iso_now();
        let task = Task::new(&task_id, TaskStatus::Working, &now, &now)
            .with_poll_interval_ms(DEFAULT_POLL_INTERVAL_MS)
            .with_ttl_ms(DEFAULT_TTL_MS);

        {
            let mut inner = self.inner.lock().await;
            evict_if_full(&mut inner)?;
            inner.order.push_back(task_id.clone());
            inner.tasks.insert(
                task_id.clone(),
                TaskEntry {
                    detail: DetailedTask::new(task.clone(), TaskPayload::Working),
                    handle: None,
                },
            );
        }

        let shared = Arc::clone(&self.inner);
        let id_for_task = task_id.clone();
        let handle = tokio::spawn(async move {
            let outcome = work.await;
            let mut inner = shared.lock().await;
            let Some(entry) = inner.tasks.get_mut(&id_for_task) else {
                return;
            };
            if entry.detail.status().is_terminal() {
                return;
            }
            let updated_at = iso_now();
            let mut base = entry.detail.task.clone();
            base.last_updated_at = updated_at;
            entry.detail = match outcome {
                Ok(call_result) => {
                    let serialized = serde_json::to_value(call_result).ok();
                    let result_object = serialized
                        .and_then(|value| value.as_object().cloned())
                        .unwrap_or_default();
                    DetailedTask::new(
                        base,
                        TaskPayload::Completed {
                            result: result_object,
                        },
                    )
                }
                Err(error) => {
                    let serialized = serde_json::to_value(error).ok();
                    let error_object = serialized
                        .and_then(|value| value.as_object().cloned())
                        .unwrap_or_default();
                    DetailedTask::new(
                        base,
                        TaskPayload::Failed {
                            error: error_object,
                        },
                    )
                }
            };
            entry.handle = None;
        });

        let mut inner = self.inner.lock().await;
        if let Some(entry) = inner.tasks.get_mut(&task_id)
            && !entry.detail.status().is_terminal()
        {
            entry.handle = Some(handle);
        }

        Ok(CreateTaskResult::new(task))
    }

    pub(crate) async fn get(&self, task_id: &str) -> Result<GetTaskResult, McpError> {
        let inner = self.inner.lock().await;
        let entry = inner
            .tasks
            .get(task_id)
            .ok_or_else(|| McpError::invalid_params(format!("unknown task: {task_id}"), None))?;
        Ok(GetTaskResult::new(entry.detail.clone()))
    }

    pub(crate) async fn cancel(&self, task_id: &str) -> Result<(), McpError> {
        let mut inner = self.inner.lock().await;
        let entry = inner
            .tasks
            .get_mut(task_id)
            .ok_or_else(|| McpError::invalid_params(format!("unknown task: {task_id}"), None))?;
        if let Some(handle) = entry.handle.take() {
            handle.abort();
        }
        if !entry.detail.status().is_terminal() {
            let mut base = entry.detail.task.clone();
            base.last_updated_at = iso_now();
            entry.detail = DetailedTask::new(base, TaskPayload::Cancelled);
        }
        Ok(())
    }
}

fn is_terminal_task(inner: &RegistryInner, id: &str) -> bool {
    inner
        .tasks
        .get(id)
        .is_some_and(|entry| entry.detail.status().is_terminal())
}

fn evict_if_full(inner: &mut RegistryInner) -> Result<(), McpError> {
    if inner.tasks.len() < MAX_TASKS {
        return Ok(());
    }
    let terminal_index: Option<usize> = inner
        .order
        .iter()
        .position(|id| is_terminal_task(inner, id));
    if let Some(index) = terminal_index
        && let Some(evicted_id) = inner.order.remove(index)
    {
        inner.tasks.remove(&evicted_id);
        return Ok(());
    }
    Err(McpError::internal_error(
        format!("task limit ({MAX_TASKS}) reached; cancel or await an active task first"),
        None,
    ))
}

fn iso_now() -> String {
    let secs = habilis_network::protocol::UnixSecs::now().as_secs();
    format_unix_secs_iso8601(secs)
}

/// Format Unix epoch seconds as UTC RFC 3339 (`YYYY-MM-DDTHH:MM:SSZ`) without
/// pulling in a date crate (Howard Hinnant's civil-from-days algorithm).
fn format_unix_secs_iso8601(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    let civil_days = days + 719_468;
    let era = civil_days.div_euclid(146_097);
    let doe = civil_days.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use rmcp::model::{CallToolResult, ErrorData as McpError};

    use super::{MAX_TASKS, McpTaskRegistry};

    fn done() -> std::future::Ready<Result<CallToolResult, McpError>> {
        std::future::ready(Ok(CallToolResult::success(Vec::new())))
    }

    /// The task runs on the runtime, so it must finish before the next spawn can evict it.
    async fn wait_until_all_finished(registry: &McpTaskRegistry) {
        loop {
            let inner = registry.inner.lock().await;
            if inner
                .tasks
                .values()
                .all(|entry| entry.detail.status().is_terminal())
            {
                return;
            }
            drop(inner);
            tokio::task::yield_now().await;
        }
    }

    async fn task_count(registry: &McpTaskRegistry) -> usize {
        registry.inner.lock().await.tasks.len()
    }

    #[tokio::test]
    async fn finished_tasks_are_evicted_oldest_first_at_the_cap() {
        let registry = McpTaskRegistry::new();
        let mut first_id = None;
        for _ in 0..MAX_TASKS * 10 {
            let created = registry
                .spawn(done())
                .await
                .expect("a finished task frees its slot");
            first_id.get_or_insert(created.task.task_id);
            wait_until_all_finished(&registry).await;
        }
        assert_eq!(
            task_count(&registry).await,
            MAX_TASKS,
            "10 times the cap of tasks must not grow the registry past it"
        );
        let first = first_id.expect("the loop spawned at least 1 task");
        assert!(
            registry.get(&first).await.is_err(),
            "the oldest finished task is the one evicted"
        );
    }

    #[tokio::test]
    async fn a_full_registry_of_running_tasks_refuses_a_new_one() {
        let registry = McpTaskRegistry::new();
        for _ in 0..MAX_TASKS {
            registry
                .spawn(std::future::pending())
                .await
                .expect("a registry below its cap takes a task");
        }
        for _ in 0..MAX_TASKS * 9 {
            assert!(
                registry.spawn(std::future::pending()).await.is_err(),
                "a running task is never evicted, so a full registry refuses"
            );
        }
        assert_eq!(
            task_count(&registry).await,
            MAX_TASKS,
            "a refused task leaves no entry behind"
        );
    }
}

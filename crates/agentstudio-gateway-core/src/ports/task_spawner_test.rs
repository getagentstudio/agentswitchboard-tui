use super::*;
#[derive(Default)]
pub(crate) struct TestSpawner;
impl TaskSpawner for TestSpawner {
    fn spawn(&self, task: BoxFuture<'static, ()>) -> SpawnedTask {
        let handle = tokio::spawn(task);
        SpawnedTask::new(move || handle.abort())
    }
}

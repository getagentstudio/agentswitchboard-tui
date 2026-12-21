use futures_util::future::BoxFuture;
pub trait TaskSpawner: Send + Sync + 'static {
    fn spawn(&self, task: BoxFuture<'static, ()>) -> SpawnedTask;
}
/// The owner keeps this handle until its worker should stop.
pub struct SpawnedTask(Option<Box<dyn FnOnce() + Send + Sync>>);
impl SpawnedTask {
    pub fn new(abort: impl FnOnce() + Send + Sync + 'static) -> Self {
        Self(Some(Box::new(abort)))
    }
}
impl Drop for SpawnedTask {
    fn drop(&mut self) {
        if let Some(abort) = self.0.take() {
            abort()
        }
    }
}
#[cfg(test)]
#[path = "task_spawner_test.rs"]
pub(crate) mod tests;

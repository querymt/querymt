/// Connection identity and lifetime, independent of how replies are encoded.
pub trait Connection: std::any::Any + Send + Sync {
    fn same_connection(&self, other: &dyn Connection) -> bool;
    fn closed(&self) -> futures_util::future::BoxFuture<'_, ()>;
}

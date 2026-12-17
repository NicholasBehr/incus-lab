pub mod archive;
pub mod incus_api;
pub mod incus_backend;
pub mod journal;
pub mod lifecycle;
pub mod local;
mod reader;
pub mod recovery;
pub mod removal;
pub mod snapshot;
pub mod staging;

pub fn timed<T>(message: &str, operation: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    eprintln!("backup-guests: {message}");
    let start = std::time::Instant::now();
    let result = operation();
    let status = if result.is_ok() {
        "completed"
    } else {
        "failed"
    };
    eprintln!(
        "backup-guests: {message} {status} after {:.1}s",
        start.elapsed().as_secs_f64()
    );
    result
}
mod worker;

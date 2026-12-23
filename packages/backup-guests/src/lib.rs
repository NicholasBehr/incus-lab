pub mod archive;
pub mod incus_api;
pub mod incus_backend;
pub mod journal;
pub mod lifecycle;
pub mod local;
mod reader;
pub mod recovery;
pub mod removal;
pub mod rolling;
pub mod snapshot;
pub mod staging;

thread_local! {static SERVICE:std::cell::RefCell<String>=const{std::cell::RefCell::new(String::new())};}

pub fn with_service<T>(name: &str, job: impl FnOnce() -> T) -> T {
    let old = SERVICE.replace(format!("{name}  "));
    let result = job();
    SERVICE.replace(old);
    result
}

pub fn timed<T>(message: &str, operation: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    SERVICE.with(|s| progress::emit(s.borrow().trim(), progress::Event::Phase(message.into())));
    let message = SERVICE.with(|prefix| format!("{}{message}", prefix.borrow()));
    eprintln!("backup-guests: {message}");
    let start = std::time::Instant::now();
    // Long uploads and checks can go minutes without Borg output. Keep
    // non-interactive logs quiet and never guess a percentage or an ETA.
    let result = if std::io::IsTerminal::is_terminal(&std::io::stderr()) {
        std::thread::scope(|scope| {
            let (done, wait) = std::sync::mpsc::channel::<()>();
            let label = &message;
            scope.spawn(move || {
                while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                    wait.recv_timeout(std::time::Duration::from_secs(15))
                {
                    eprintln!(
                        "backup-guests: {label}   {}s elapsed",
                        start.elapsed().as_secs()
                    );
                }
            });
            let result = operation();
            drop(done);
            result
        })
    } else {
        operation()
    };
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

pub mod policy;

pub use operation_progress as progress;

pub(crate) fn image_cached() {
    SERVICE.with(|s| progress::emit(s.borrow().trim(), progress::Event::ImageCached));
}

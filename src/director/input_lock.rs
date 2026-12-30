use anyhow::{anyhow, Context, Result};
use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::marker::PhantomData;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

const RETRY_INTERVAL: Duration = Duration::from_millis(20);
const LOCK_TIMEOUT: Duration = Duration::from_secs(10);

thread_local! {
    static LOCK_DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Aynı oturumdaki ayrı süreçlerin ve iş parçacıklarının girdi olaylarını birbirine karıştırmasını önler.
pub struct InputLock {
    _file: Option<File>,
    _not_send: PhantomData<*const ()>,
}

impl Drop for InputLock {
    fn drop(&mut self) {
        // Kilit dosyası bu metot bittikten sonra kapanır; sayaç sıfırlanınca flock serbest kalır.
        LOCK_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

pub fn acquire() -> Result<InputLock> {
    let path = crate::eyes::vision::runtime_dir().join("input.lock");
    acquire_at(&path, LOCK_TIMEOUT)
}

fn acquire_at(path: &Path, timeout: Duration) -> Result<InputLock> {
    if LOCK_DEPTH.with(|d| d.get()) > 0 {
        // İç içe çağrılarda aynı iş parçacığı kilidi zaten tuttuğundan yeni flock alınmaz.
        LOCK_DEPTH.with(|d| d.set(d.get() + 1));
        return Ok(InputLock {
            _file: None,
            _not_send: PhantomData,
        });
    }

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("girdi kilit dosyası açılamadı: {}", path.display()))?;

    let start = Instant::now();
    loop {
        crate::director::cancel::check()?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            LOCK_DEPTH.with(|d| d.set(d.get() + 1));
            return Ok(InputLock {
                _file: Some(file),
                _not_send: PhantomData,
            });
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(e) if e == libc::EWOULDBLOCK || e == libc::EAGAIN => {
                if start.elapsed() >= timeout {
                    return Err(anyhow!(
                        "INPUT_BUSY: başka bir ajan şu an girdi gönderiyor, birazdan yeniden dene"
                    ));
                }
                thread::sleep(RETRY_INTERVAL);
            }
            _ => {
                return Err(err)
                    .with_context(|| format!("girdi kilidi alınamadı: {}", path.display()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_lock_path(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pc-eye-input-lock-test-{}-{}",
            std::process::id(),
            name
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir.join("input.lock")
    }

    #[test]
    fn nested_acquire_does_not_deadlock() {
        let path = test_lock_path("nested");
        let dir = path.parent().map(Path::to_path_buf);
        {
            let _outer = acquire_at(&path, Duration::from_millis(200)).unwrap();
            assert_eq!(LOCK_DEPTH.with(|d| d.get()), 1);
            let _inner = acquire_at(&path, Duration::from_millis(50)).unwrap();
            assert_eq!(LOCK_DEPTH.with(|d| d.get()), 2);
        }
        assert_eq!(LOCK_DEPTH.with(|d| d.get()), 0);
        if let Some(d) = dir {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[test]
    fn other_thread_blocked_while_held() {
        let path = test_lock_path("contention");
        let dir = path.parent().map(Path::to_path_buf);
        let guard = acquire_at(&path, Duration::from_millis(200)).unwrap();

        let p2 = path.clone();
        let blocked = thread::spawn(move || acquire_at(&p2, Duration::from_millis(60)).err().map(|e| e.to_string()))
            .join()
            .unwrap();
        let msg = blocked.unwrap_or_default();
        assert!(msg.contains("INPUT_BUSY"), "beklenen INPUT_BUSY, gelen: {msg}");

        drop(guard);
        let p3 = path.clone();
        let acquired_after = thread::spawn(move || acquire_at(&p3, Duration::from_millis(200)).is_ok())
            .join()
            .unwrap();
        assert!(acquired_after);

        if let Some(d) = dir {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

//! MCP çağrısı üst süreyi aşınca istemci "iptal" görür; arkadaki iş parçacığı ise durdurulamaz.
//! Bu bayrak o iş parçacığının sonraki her girdisini reddeder: ajan yeni bir adıma geçmişken eski
//! çağrının geç kalan tıklaması ya da yazması ekrana düşmesin.

use anyhow::{anyhow, Result};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub type CancelFlag = Arc<AtomicBool>;

thread_local! {
    static CURRENT: RefCell<Option<CancelFlag>> = const { RefCell::new(None) };
}

/// Bu iş parçacığındaki eylemleri bayrağa bağlar.
pub fn bind(flag: CancelFlag) {
    CURRENT.with(|c| *c.borrow_mut() = Some(flag));
}

/// Her girdi ve başlatma işleminden hemen önce çağrılır. CLI'da bayrak yoktur;
/// kullanıcının durdurması ve salt okunur kip orada da geçerlidir.
pub fn check() -> Result<()> {
    let cancelled = CURRENT.with(|c| c.borrow().as_ref().map_or(false, |f| f.load(Ordering::SeqCst)));
    if cancelled {
        Err(anyhow!("ACTION_CANCELLED: çağrı üst süreyi aştı, kalan girdiler gönderilmedi"))
    } else {
        crate::director::control::check_input()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_bound_thread_is_cancelled() {
        let flag = CancelFlag::default();
        let f = flag.clone();
        std::thread::spawn(move || {
            bind(f.clone());
            assert!(check().is_ok());
            f.store(true, Ordering::SeqCst);
            assert!(check().is_err());
        })
        .join()
        .unwrap();
        assert!(check().is_ok());
    }
}

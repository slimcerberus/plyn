//! `SessionAdapter`'s erase against a session file the process cannot remove: the erase stays
//! pending and retryable and is never reported complete early. The session FILE half is
//! `plex::session`'s; the adapter that drives the erase sits above that layer, so the grading lives
//! here (it was one of `plex::session`'s persistence tests).

use plx_plex::plex::session::{cache_revoked, redirect_for_test, save, Session};
use libc;

/// The session file redirected into a directory of this test's own, handed back on drop. The same
/// scratch `plex::session`'s persistence tests use; theirs is private to that module.
struct ScratchSession {
    dir: std::path::PathBuf,
}

impl ScratchSession {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir()
            .join(format!("plxnative-session-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir); // a previous run that died mid-test
        std::fs::create_dir_all(&dir).expect("a writable temp dir");
        redirect_for_test(Some(dir.join("auth.json")));
        Self { dir }
    }
    fn file(&self) -> std::path::PathBuf {
        self.dir.join("auth.json")
    }
}

impl Drop for ScratchSession {
    fn drop(&mut self) {
        redirect_for_test(None);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn signed_in() -> Session {
    Session {
        client_id: "cid-1".into(),
        account_token: "acct".into(),
        ..Default::default()
    }
}

#[test]
fn p1_adapter_does_not_complete_an_erase_with_an_incomplete_sweep() {
    let _serial = plx_base::testlock::serial();
    let file = ScratchSession::new("p1-adapter-erase");
    save(&signed_in());
    let dir = file.file().parent().unwrap().to_path_buf();
    // Neither unlink (directory) nor neutralize (file) is permitted: a real survivor.
    // WSL does not enforce chmod directory/file write bits, so inject faults through the
    // storage seams instead of relying on permissions.
    let mt = unsafe { plx_base::task::MainThread::assume() };
    let mut adapter = crate::app::adapters::session::SessionAdapter::live_resources_for_test(&mt, false);
    let mut meta = plx_data::stores::metadata::MetadataStore::default();
    {
        let _unlink_fault = plx_os::storage::UnlinkFaultForTest::install(&dir, libc::EROFS);
        let _neutralize_fault = plx_plex::plex::session::NeutralizeFaultForTest::install(&dir, libc::EACCES);
        assert!(adapter.begin_erase(1, false, &mut meta).is_none());
        plx_base::storage_worker::drain_for_test();
        assert!(adapter.take_erased(&mut meta).is_none(), "incomplete erase must remain retryable");
        assert!(cache_revoked());
    }
    // Faults dropped: the erase can now complete on retry.
    struct ResetClock;
    impl Drop for ResetClock { fn drop(&mut self) { crate::app::clock::set_replay(0); } }
    let _clock = ResetClock;
    crate::app::clock::set_replay(crate::app::clock::now().wrapping_add(1_000));
    let completed = adapter.take_erased(&mut meta);
    plx_base::storage_worker::drain_for_test();
    let completed = completed.or_else(|| adapter.take_erased(&mut meta));
    assert!(matches!(completed, Some(plx_session::auth::owner::SessionEvent::Erased { epoch: 1, .. })),
        "the same pending erase completes only after a successful retry");
    assert!(cache_revoked());
}

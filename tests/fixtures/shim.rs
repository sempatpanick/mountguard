//! Stand-in for a shim whose namespace init ignores SIGTERM. Only run from
//! tests/drain-loop.sh inside its disposable PID and mount namespaces.
use std::{fs, process::Command};

unsafe extern "C" {
    fn unshare(flags: i32) -> i32;
    fn clock_gettime(clock: i32, ts: *mut [i64; 2]) -> i32;
}

fn main() {
    if std::env::args().any(|arg| arg == "--shim-only") {
        std::thread::sleep(std::time::Duration::from_secs(180));
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--timestamp") {
        let mut ts = [0i64; 2];
        // SAFETY: the Linux 64-bit test runners use two longs for timespec.
        assert_eq!(unsafe { clock_gettime(1, &mut ts) }, 0);
        println!("{}", ts[0] * 1_000_000 + ts[1] / 1000);
        return;
    }
    const CLONE_NEWPID: i32 = 0x20000000;
    // SAFETY: unshare takes an integer flag. The next child becomes PID 1
    // in a private namespace and cannot address tasks in the test runner.
    assert_eq!(unsafe { unshare(CLONE_NEWPID) }, 0);
    let mut init = Command::new("/bin/sleep").arg("180").spawn().unwrap();
    fs::write("init.pid", init.id().to_string()).unwrap();
    init.wait().unwrap();
}

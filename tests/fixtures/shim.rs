//! Stand-in for a shim whose namespace init ignores SIGTERM. Only run from
//! tests/drain-loop.sh inside its disposable PID and mount namespaces.
use std::{fs, process::Command};

unsafe extern "C" {
    fn unshare(flags: i32) -> i32;
}

fn main() {
    const CLONE_NEWPID: i32 = 0x20000000;
    // SAFETY: unshare takes an integer flag. The next child becomes PID 1
    // in a private namespace and cannot address tasks in the test runner.
    assert_eq!(unsafe { unshare(CLONE_NEWPID) }, 0);
    let mut init = Command::new("/bin/sleep").arg("120").spawn().unwrap();
    fs::write("init.pid", init.id().to_string()).unwrap();
    init.wait().unwrap();
}

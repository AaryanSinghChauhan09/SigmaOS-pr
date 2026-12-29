#![forbid(unsafe_code)]
use sigmaos_pr::pr_run;
use std::env;
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;

fn os_bytes(s: &OsString) -> Vec<u8> {
    s.as_os_str().as_bytes().to_vec()
}

fn main() {
    let mut args: Vec<Vec<u8>> = env::args_os().skip(1).map(|a| os_bytes(&a)).collect();
    let argv0 = env::args_os()
        .next()
        .map(|a| os_bytes(&a))
        .unwrap_or_else(|| b"pr".to_vec());
    let _ = &mut args;
    pr_run(b"pr", &argv0, &args);
}

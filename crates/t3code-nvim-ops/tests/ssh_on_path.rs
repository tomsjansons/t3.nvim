//! `SshRemoteFiles::new` runs whatever `ssh` is first on PATH. The only test in this binary,
//! so changing PATH can't race another test.
use std::os::unix::fs::PermissionsExt;
use t3code_nvim_ops::{RemoteFiles, SshRemoteFiles};

#[test]
fn default_program_is_ssh_on_path() {
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = d.path().join("log");
    let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\ncat > /dev/null\n", log.display());
    std::fs::write(bin.join("ssh"), script).unwrap();
    std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    std::env::set_var("PATH", path);
    let f = d.path().join("f");
    std::fs::write(&f, b"x").unwrap();
    SshRemoteFiles::new(d.path().join("ctl")).copy_to("somehost", &f, "/tmp/t3code-nvim/f").unwrap();
    let args = std::fs::read_to_string(&log).unwrap();
    assert!(args.lines().any(|l| l == "somehost"), "{args}");
}

//! Linux process confinement for shell commands.

use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::fs;
    use std::io::{Seek, SeekFrom, Write};
    use std::os::fd::AsRawFd;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use rustix::io::{FdFlags, fcntl_setfd};
    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
        SeccompRule, TargetArch,
    };

    const SANDBOX_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

    pub fn helper_path() -> Result<PathBuf, String> {
        let executable = std::env::current_exe()
            .map_err(|error| format!("Cannot locate HomeCode executable: {error}"))?;
        let directory = executable
            .parent()
            .ok_or_else(|| "HomeCode executable has no parent directory".to_string())?;

        let mut candidates = vec![directory.join("homecode-sandbox-helper")];
        if directory.file_name().is_some_and(|name| name == "deps")
            && let Some(target_dir) = directory.parent()
        {
            candidates.push(target_dir.join("homecode-sandbox-helper"));
        }

        candidates
            .into_iter()
            .find(|candidate| candidate.is_file())
            .and_then(|candidate| fs::canonicalize(candidate).ok())
            .ok_or_else(|| {
                "Linux Bash sandbox helper is missing; install homecode-sandbox-helper beside HomeCode".to_string()
            })
    }

    pub fn run_helper() -> Result<i32, String> {
        let (worktree, cwd, command) = parse_args(std::env::args_os().skip(1))?;
        let worktree = fs::canonicalize(&worktree)
            .map_err(|error| format!("Cannot resolve sandbox workspace: {error}"))?;
        let cwd = fs::canonicalize(&cwd)
            .map_err(|error| format!("Cannot resolve command working directory: {error}"))?;
        if !worktree.is_dir() || !cwd.starts_with(&worktree) {
            return Err("Sandbox working directory must be inside the selected workspace".into());
        }
        if worktree == Path::new("/") {
            return Err("The filesystem root cannot be used as a sandbox workspace".into());
        }

        let bwrap = find_bwrap()?;
        check_bwrap_features(&bwrap)?;
        let helper = std::env::current_exe()
            .map_err(|error| format!("Cannot locate sandbox helper executable: {error}"))?;
        let seccomp_file = seccomp_filter_file()?;
        let seccomp_fd = seccomp_file.as_raw_fd().to_string();

        let mut args = vec![
            "--unshare-all".to_string(),
            "--unshare-user".to_string(),
            "--disable-userns".to_string(),
            "--die-with-parent".to_string(),
            "--new-session".to_string(),
            "--cap-drop".to_string(),
            "ALL".to_string(),
            "--seccomp".to_string(),
            seccomp_fd,
        ];

        for system_dir in ["/usr", "/etc"] {
            let path = Path::new(system_dir);
            if path.is_dir() {
                push_bind(&mut args, "--ro-bind", path, path);
            }
        }
        for alias in ["/bin", "/sbin", "/lib", "/lib64"] {
            let path = Path::new(alias);
            if !path.exists() {
                continue;
            }
            let resolved = fs::canonicalize(path)
                .map_err(|error| format!("Cannot resolve system path {alias}: {error}"))?;
            if resolved.starts_with("/usr") {
                let target = resolved
                    .strip_prefix("/")
                    .map_err(|error| error.to_string())?;
                args.extend([
                    "--symlink".to_string(),
                    target.display().to_string(),
                    alias.into(),
                ]);
            } else {
                push_bind(&mut args, "--ro-bind", path, path);
            }
        }

        for secret in [
            "/etc/shadow",
            "/etc/gshadow",
            "/etc/sudoers",
            "/etc/sudoers.d",
            "/etc/ssh",
            "/etc/ssl/private",
            "/etc/npmrc",
            "/etc/pip.conf",
            "/etc/gitconfig",
            "/etc/containers",
            "/etc/docker",
            "/etc/kubernetes",
        ] {
            let path = Path::new(secret);
            if path.is_dir() {
                args.extend(["--tmpfs".into(), secret.into()]);
            } else if path.exists() {
                args.extend(["--ro-bind".into(), "/dev/null".into(), secret.into()]);
            }
        }

        args.extend([
            "--proc".into(),
            "/proc".into(),
            "--dev".into(),
            "/dev".into(),
            "--tmpfs".into(),
            "/tmp".into(),
            "--dir".into(),
            "/tmp/cargo".into(),
            "--dir".into(),
            "/tmp/home".into(),
            "--tmpfs".into(),
            "/home".into(),
            "--tmpfs".into(),
            "/run".into(),
        ]);

        for parent in missing_mount_dirs(&worktree) {
            args.extend(["--dir".into(), parent.display().to_string()]);
        }
        push_bind(&mut args, "--bind", &worktree, &worktree);

        // Keep common Rust toolchains and dependency sources usable without exposing
        // Cargo credentials, global config, or the rest of the user's home directory.
        let mut rustup_bound = false;
        if let Some(home) = directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf()) {
            let cargo = home.join(".cargo");
            let cargo_bin = cargo.join("bin");
            if cargo_bin.is_dir() {
                push_bind(
                    &mut args,
                    "--ro-bind",
                    &cargo_bin,
                    Path::new("/homecode-cargo-bin"),
                );
            }
            for cache in ["registry", "git"] {
                let source = cargo.join(cache);
                if source.is_dir() {
                    let target = Path::new("/tmp/cargo").join(cache);
                    args.extend(["--dir".into(), target.display().to_string()]);
                    push_bind(&mut args, "--ro-bind", &source, &target);
                }
            }
            let rustup = home.join(".rustup");
            if rustup.is_dir() {
                push_bind(
                    &mut args,
                    "--ro-bind",
                    &rustup,
                    Path::new("/homecode-rustup"),
                );
                rustup_bound = true;
            }
        }

        if helper.starts_with(&worktree) || helper.starts_with("/usr") {
            args.extend([
                "--ro-bind".into(),
                "/dev/null".into(),
                helper.display().to_string(),
            ]);
        }
        for (secret, is_directory) in secret_files(&worktree) {
            if is_directory {
                args.extend(["--tmpfs".into(), secret.display().to_string()]);
            } else {
                args.extend([
                    "--ro-bind".into(),
                    "/dev/null".into(),
                    secret.display().to_string(),
                ]);
            }
        }

        args.extend([
            "--chdir".into(),
            cwd.display().to_string(),
            "--clearenv".into(),
            "--setenv".into(),
            "PATH".into(),
            format!("/homecode-cargo-bin:{SANDBOX_PATH}"),
            "--setenv".into(),
            "HOME".into(),
            "/tmp/home".into(),
            "--setenv".into(),
            "TMPDIR".into(),
            "/tmp".into(),
            "--setenv".into(),
            "CARGO_HOME".into(),
            "/tmp/cargo".into(),
            "--setenv".into(),
            "CARGO_NET_OFFLINE".into(),
            "true".into(),
            "--setenv".into(),
            "GIT_CONFIG_NOSYSTEM".into(),
            "1".into(),
            "--setenv".into(),
            "GIT_CONFIG_GLOBAL".into(),
            "/dev/null".into(),
        ]);
        // The bind above lives at /homecode-rustup inside the sandbox only; the host
        // path never exists, so key the toolchain env off what we actually bound.
        if rustup_bound {
            args.extend([
                "--setenv".into(),
                "RUSTUP_HOME".into(),
                "/homecode-rustup".into(),
            ]);
        }
        args.extend(["--".into(), "/bin/bash".into(), "-c".into(), command]);

        let status = Command::new(&bwrap)
            .args(args)
            .env_clear()
            .env("PATH", SANDBOX_PATH)
            .stdin(Stdio::null())
            .status()
            .map_err(|error| format!("Cannot start Bubblewrap: {error}"))?;
        Ok(status.code().unwrap_or(128))
    }

    fn parse_args(
        args: impl Iterator<Item = OsString>,
    ) -> Result<(PathBuf, PathBuf, String), String> {
        let mut args = args;
        let mut worktree = None;
        let mut cwd = None;
        let mut command = None;
        while let Some(key) = args.next() {
            let value = args
                .next()
                .ok_or_else(|| format!("Missing value for {}", key.to_string_lossy()))?;
            match key.to_str() {
                Some("--workspace") => worktree = Some(PathBuf::from(value)),
                Some("--cwd") => cwd = Some(PathBuf::from(value)),
                Some("--command") => command = Some(value),
                _ => {
                    return Err(format!(
                        "Unknown sandbox helper argument: {}",
                        key.to_string_lossy()
                    ));
                }
            }
        }
        let command = command
            .ok_or_else(|| "Missing --command".to_string())?
            .into_string()
            .map_err(|value| format!("Command is not valid UTF-8: {}", value.to_string_lossy()))?;
        Ok((
            worktree.ok_or_else(|| "Missing --workspace".to_string())?,
            cwd.ok_or_else(|| "Missing --cwd".to_string())?,
            command,
        ))
    }

    fn find_bwrap() -> Result<PathBuf, String> {
        ["/usr/bin/bwrap", "/bin/bwrap", "/usr/local/bin/bwrap"]
            .into_iter()
            .map(PathBuf::from)
            .find(|path| path.is_file())
            .ok_or_else(|| "Bubblewrap is required for Linux Bash commands".to_string())
    }

    fn check_bwrap_features(bwrap: &Path) -> Result<(), String> {
        let output = Command::new(bwrap)
            .arg("--help")
            .env_clear()
            .env("PATH", SANDBOX_PATH)
            .output()
            .map_err(|error| format!("Cannot inspect Bubblewrap: {error}"))?;
        let help = String::from_utf8_lossy(&output.stdout);
        for feature in [
            "--unshare-all",
            "--unshare-user",
            "--disable-userns",
            "--die-with-parent",
            "--new-session",
            "--cap-drop",
            "--seccomp",
            "--clearenv",
        ] {
            if !help.contains(feature) {
                return Err(format!(
                    "Bubblewrap does not support required option {feature}"
                ));
            }
        }
        Ok(())
    }

    fn push_bind(args: &mut Vec<String>, option: &str, source: &Path, target: &Path) {
        args.extend([
            option.to_string(),
            source.display().to_string(),
            target.display().to_string(),
        ]);
    }

    fn missing_mount_dirs(path: &Path) -> Vec<PathBuf> {
        let mut result: Vec<PathBuf> = path
            .ancestors()
            .filter(|entry| *entry != Path::new("/"))
            .map(Path::to_path_buf)
            .collect();
        result.reverse();
        result
    }

    fn secret_files(worktree: &Path) -> Vec<(PathBuf, bool)> {
        let mut secrets = Vec::new();
        let git_dir = worktree.join(".git");
        if git_dir.is_dir() {
            for path in [git_dir.join("config"), git_dir.join("config.worktree")] {
                if path.is_file() {
                    secrets.push((path, false));
                }
            }
            let hooks = git_dir.join("hooks");
            if hooks.is_dir() {
                secrets.push((hooks, true));
            }
        }
        let mut pending = vec![(worktree.to_path_buf(), 0_u8)];
        while let Some((directory, depth)) = pending.pop() {
            let Ok(entries) = fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let file_name = entry.file_name();
                let name = file_name.to_string_lossy();
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    if homecode_core::permission::is_sensitive_path(&path.to_string_lossy()) {
                        secrets.push((path, true));
                    } else if depth < 12
                        && !matches!(
                            name.as_ref(),
                            ".git"
                                | "target"
                                | "node_modules"
                                | "vendor"
                                | ".venv"
                                | "venv"
                                | "dist"
                                | "build"
                                | ".next"
                                | ".cache"
                                | ".gradle"
                                | ".tox"
                                | "coverage"
                        )
                    {
                        pending.push((path, depth + 1));
                    }
                } else if entry.file_type().is_ok_and(|kind| kind.is_file())
                    && homecode_core::permission::is_sensitive_path(&path.to_string_lossy())
                {
                    secrets.push((path, false));
                }
            }
        }
        secrets
    }

    fn seccomp_filter_file() -> Result<fs::File, String> {
        let mut rules = BTreeMap::new();
        for syscall in [
            libc::SYS_ptrace,
            libc::SYS_process_vm_readv,
            libc::SYS_process_vm_writev,
            libc::SYS_request_key,
            libc::SYS_io_uring_setup,
            libc::SYS_io_uring_enter,
            libc::SYS_io_uring_register,
            libc::SYS_connect,
            libc::SYS_accept,
            libc::SYS_accept4,
            libc::SYS_bind,
            libc::SYS_listen,
            libc::SYS_getpeername,
            libc::SYS_getsockname,
            libc::SYS_shutdown,
            libc::SYS_sendto,
            libc::SYS_sendmmsg,
            libc::SYS_recvmmsg,
            libc::SYS_getsockopt,
            libc::SYS_setsockopt,
            libc::SYS_unshare,
            libc::SYS_setns,
            libc::SYS_mount,
            libc::SYS_umount2,
            libc::SYS_pivot_root,
            libc::SYS_bpf,
            libc::SYS_perf_event_open,
            libc::SYS_userfaultfd,
            libc::SYS_kexec_load,
            libc::SYS_init_module,
            libc::SYS_finit_module,
            libc::SYS_delete_module,
        ] {
            rules.insert(syscall, Vec::new());
        }
        let non_unix_socket = SeccompRule::new(vec![
            SeccompCondition::new(
                0,
                SeccompCmpArgLen::Dword,
                SeccompCmpOp::Ne,
                libc::AF_UNIX as u64,
            )
            .map_err(|error| format!("Cannot build seccomp socket rule: {error}"))?,
        ])
        .map_err(|error| format!("Cannot build seccomp socket rule: {error}"))?;
        rules.insert(libc::SYS_socket, vec![non_unix_socket.clone()]);
        rules.insert(libc::SYS_socketpair, vec![non_unix_socket]);

        let architecture: TargetArch = std::env::consts::ARCH
            .try_into()
            .map_err(|_| format!("Seccomp is unsupported on {}", std::env::consts::ARCH))?;
        let filter = SeccompFilter::new(
            rules,
            SeccompAction::Allow,
            SeccompAction::Errno(libc::EPERM as u32),
            architecture,
        )
        .map_err(|error| format!("Cannot create seccomp filter: {error}"))?;
        let program: BpfProgram = filter
            .try_into()
            .map_err(|error| format!("Cannot compile seccomp filter: {error}"))?;

        let mut file = tempfile::tempfile()
            .map_err(|error| format!("Cannot create seccomp filter file: {error}"))?;
        for instruction in program {
            file.write_all(&instruction.code.to_ne_bytes())
                .and_then(|()| file.write_all(&[instruction.jt, instruction.jf]))
                .and_then(|()| file.write_all(&instruction.k.to_ne_bytes()))
                .map_err(|error| format!("Cannot write seccomp filter: {error}"))?;
        }
        file.flush()
            .and_then(|()| file.seek(SeekFrom::Start(0)).map(|_| ()))
            .map_err(|error| format!("Cannot prepare seccomp filter: {error}"))?;
        // This helper is a single-threaded launcher. Keep only this descriptor
        // inheritable so Bubblewrap can read the BPF program at exec time.
        fcntl_setfd(&file, FdFlags::empty())
            .map_err(|error| format!("Cannot pass seccomp filter to Bubblewrap: {error}"))?;
        Ok(file)
    }

    pub fn run() -> i32 {
        match run_helper() {
            Ok(code) => code,
            Err(error) => {
                eprintln!("homecode-sandbox-helper: {error}");
                125
            }
        }
    }

    pub fn workspace_args(worktree: &Path, cwd: &Path, command: &str) -> [OsString; 6] {
        [
            "--workspace".into(),
            worktree.as_os_str().to_owned(),
            "--cwd".into(),
            cwd.as_os_str().to_owned(),
            "--command".into(),
            OsString::from(command),
        ]
    }
}

#[cfg(target_os = "linux")]
pub fn helper_path() -> Result<PathBuf, String> {
    linux::helper_path()
}

#[cfg(target_os = "linux")]
pub fn run_helper() -> i32 {
    linux::run()
}

#[cfg(target_os = "linux")]
pub fn helper_args(worktree: &Path, cwd: &Path, command: &str) -> [std::ffi::OsString; 6] {
    linux::workspace_args(worktree, cwd, command)
}

#[cfg(not(target_os = "linux"))]
pub fn helper_path() -> Result<PathBuf, String> {
    Err("The managed Bash sandbox is currently available on Linux only".into())
}

#[cfg(not(target_os = "linux"))]
pub fn run_helper() -> i32 {
    eprintln!("homecode-sandbox-helper: managed shell sandbox is available on Linux only");
    125
}

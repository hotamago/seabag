//! Give up every right that the job does not need, before the archive is looked at.
//!
//! Landlock limits the files, seccomp the system calls. Both only ever take rights away from this process. On a kernel
//! that lacks one of them the job runs without it.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use landlock::{
    ABI, Access, AccessFs, AccessNet, BitFlags, Ruleset, RulesetAttr, RulesetCreatedAttr, Scope,
    path_beneath_rules,
};
use seccompiler::{BpfProgram, SeccompAction, SeccompFilter};

use crate::{create::parent, location::family, proto::Job};

/// What the libraries look at while they run: locale data, the number of cores, the free memory.
const SYSTEM: [&str; 6] = ["/usr", "/lib", "/lib64", "/etc", "/proc", "/sys/fs/cgroup"];

/// Files and folders a job works on.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Needs {
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
}

impl Needs {
    pub fn of(job: &Job) -> Needs {
        let neighbours = |path: &Path| vec![parent(path).to_owned()];
        match job {
            Job::List { archive } | Job::Test { archive } => {
                Needs { read: family(&archive.path), write: Vec::new() }
            }
            Job::Extract(job) => Needs { read: family(&job.archive.path), write: vec![job.dest.clone()] },
            Job::Create(job) => Needs { read: job.sources.clone(), write: neighbours(&job.output) },
            Job::Edit(job) => {
                let sources = job.changes.iter().filter_map(|change| match change {
                    crate::proto::Change::Add { sources, .. } => Some(sources.clone()),
                    _ => None,
                });
                Needs { read: sources.flatten().collect(), write: neighbours(&job.archive.path) }
            }
            Job::Hash { files, .. } => Needs { read: files.clone(), write: Vec::new() },
        }
    }
}

/// Call this while the process has one thread: Landlock does not reach threads that exist already.
pub fn enter(needs: &Needs) -> anyhow::Result<()> {
    limit_process();
    limit_files(needs)?;
    limit_system_calls()
}

/// The memory of the worker holds passwords.
fn limit_process() {
    let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: plain system calls. Without them a crash could write a core file.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0);
        libc::setrlimit(libc::RLIMIT_CORE, &none);
    }
}

fn limit_files(needs: &Needs) -> anyhow::Result<()> {
    let abi = ABI::V6;
    let read = AccessFs::ReadFile | AccessFs::ReadDir;
    let write: BitFlags<AccessFs> = AccessFs::from_all(abi)
        & !(AccessFs::Execute | AccessFs::MakeChar | AccessFs::MakeBlock | AccessFs::IoctlDev);
    Ruleset::default()
        .handle_access(AccessFs::from_all(abi))?
        .handle_access(AccessNet::from_all(abi))?
        .scope(Scope::from_all(abi))?
        .create()?
        .add_rules(path_beneath_rules(SYSTEM, read))?
        .add_rules(path_beneath_rules(&needs.read, read))?
        .add_rules(path_beneath_rules(&needs.write, write))?
        .restrict_self()?;
    Ok(())
}

fn limit_system_calls() -> anyhow::Result<()> {
    // Nothing here is needed to read and write files; everything here is useful to someone who took over the process.
    let denied = [
        libc::SYS_socket,
        libc::SYS_connect,
        libc::SYS_bind,
        libc::SYS_execve,
        libc::SYS_execveat,
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        libc::SYS_kill,
        libc::SYS_mount,
        libc::SYS_umount2,
        libc::SYS_unshare,
        libc::SYS_setns,
        libc::SYS_chroot,
        libc::SYS_pivot_root,
        libc::SYS_bpf,
        libc::SYS_perf_event_open,
        libc::SYS_userfaultfd,
        libc::SYS_io_uring_setup,
        libc::SYS_keyctl,
        libc::SYS_add_key,
        libc::SYS_request_key,
    ];
    let filter = SeccompFilter::new(
        denied.into_iter().map(|call| (call, Vec::new())).collect::<BTreeMap<_, _>>(),
        SeccompAction::Allow,
        SeccompAction::Errno(libc::EPERM as u32),
        std::env::consts::ARCH.try_into()?,
    )?;
    seccompiler::apply_filter(&BpfProgram::try_from(filter)?)?;
    Ok(())
}

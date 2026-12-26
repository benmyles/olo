//! Linux scheduling (`sched_setattr` uclamp, `SCHED_*`, `ioprio_set`) and
//! process hardening (`prctl`, `close_range`, `rlimit`).

use olo_pal_core_api::{
    PalError, PalResult,
    process::{Pid, Signal, Tid},
    sched::{
        AllocatorControl as AllocatorControlTrait, IoPriorityClass,
        ProcessHardening as ProcessHardeningTrait, ResourceKind, ResourceLimit, SchedulePolicy,
        ThreadScheduler as ThreadSchedulerTrait, UtilClamp,
    },
};

use crate::{last_os_err, signal_to_raw};

#[repr(C)]
struct SchedAttr {
    size: u32,
    sched_policy: u32,
    sched_flags: u64,
    sched_nice: i32,
    sched_priority: u32,
    sched_runtime: u64,
    sched_deadline: u64,
    sched_period: u64,
    sched_util_min: u32,
    sched_util_max: u32,
}

const SCHED_FLAG_KEEP_POLICY: u64 = 0x08;
const SCHED_FLAG_KEEP_PARAMS: u64 = 0x10;
const SCHED_FLAG_UTIL_CLAMP_MIN: u64 = 0x20;
const SCHED_FLAG_UTIL_CLAMP_MAX: u64 = 0x40;

const IOPRIO_WHO_PROCESS: libc::c_int = 1;
const IOPRIO_CLASS_RT: u32 = 1;
const IOPRIO_CLASS_BE: u32 = 2;
const IOPRIO_CLASS_IDLE: u32 = 3;

#[derive(Debug, Default, Clone, Copy)]
pub struct ThreadScheduler;

impl ThreadSchedulerTrait for ThreadScheduler {
    fn set_nice(pid: Pid, nice: i32) -> PalResult<()> {
        // SAFETY: setpriority on PRIO_PROCESS.
        if unsafe { libc::setpriority(libc::PRIO_PROCESS, pid.0, nice) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn set_policy(tid: Tid, policy: SchedulePolicy, reset_on_fork: bool) -> PalResult<()> {
        let (mut raw_policy, prio) = match policy {
            SchedulePolicy::Normal => (libc::SCHED_OTHER, 0),
            SchedulePolicy::Batch => (libc::SCHED_BATCH, 0),
            SchedulePolicy::Idle => (libc::SCHED_IDLE, 0),
            SchedulePolicy::Fifo { priority } => (libc::SCHED_FIFO, priority as libc::c_int),
            SchedulePolicy::RoundRobin { priority } => (libc::SCHED_RR, priority as libc::c_int),
            SchedulePolicy::Deadline => return Err(PalError::Unsupported("SCHED_DEADLINE via set_policy")),
        };
        if reset_on_fork {
            raw_policy |= libc::SCHED_RESET_ON_FORK;
        }
        let mut param: libc::sched_param = unsafe { std::mem::zeroed() };
        param.sched_priority = prio;
        // SAFETY: sched_setscheduler with valid sched_param.
        if unsafe { libc::sched_setscheduler(tid.0 as libc::pid_t, raw_policy, &param) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn get_policy(tid: Tid) -> PalResult<SchedulePolicy> {
        // SAFETY: sched_getscheduler has no memory safety preconditions.
        let raw = unsafe { libc::sched_getscheduler(tid.0 as libc::pid_t) };
        if raw < 0 {
            return Err(last_os_err());
        }
        let base = raw & !libc::SCHED_RESET_ON_FORK;
        let mut param: libc::sched_param = unsafe { std::mem::zeroed() };
        // SAFETY: sched_getparam initializes param.
        let _ = unsafe { libc::sched_getparam(tid.0 as libc::pid_t, &mut param) };
        let prio = param.sched_priority.max(0) as u32;
        Ok(match base {
            libc::SCHED_OTHER => SchedulePolicy::Normal,
            libc::SCHED_BATCH => SchedulePolicy::Batch,
            libc::SCHED_IDLE => SchedulePolicy::Idle,
            libc::SCHED_FIFO => SchedulePolicy::Fifo { priority: prio },
            libc::SCHED_RR => SchedulePolicy::RoundRobin { priority: prio },
            libc::SCHED_DEADLINE => SchedulePolicy::Deadline,
            _ => SchedulePolicy::Normal,
        })
    }

    fn set_util_clamp(tid: Tid, clamp: UtilClamp) -> PalResult<()> {
        let mut flags = SCHED_FLAG_KEEP_POLICY | SCHED_FLAG_KEEP_PARAMS;
        if clamp.min.is_some() {
            flags |= SCHED_FLAG_UTIL_CLAMP_MIN;
        }
        if clamp.max.is_some() {
            flags |= SCHED_FLAG_UTIL_CLAMP_MAX;
        }
        let attr = SchedAttr {
            size: std::mem::size_of::<SchedAttr>() as u32,
            sched_policy: 0,
            sched_flags: flags,
            sched_nice: 0,
            sched_priority: 0,
            sched_runtime: 0,
            sched_deadline: 0,
            sched_period: 0,
            sched_util_min: clamp.min.unwrap_or(0).min(1024),
            sched_util_max: clamp.max.unwrap_or(1024).min(1024),
        };
        // SAFETY: SYS_sched_setattr with valid SchedAttr struct and its size.
        let rc = unsafe { libc::syscall(libc::SYS_sched_setattr, tid.0 as libc::pid_t, &attr as *const SchedAttr, 0u32) };
        if rc == 0 { Ok(()) } else { Err(last_os_err()) }
    }

    fn get_util_clamp(tid: Tid) -> PalResult<UtilClamp> {
        let mut attr: SchedAttr = unsafe { std::mem::zeroed() };
        // SAFETY: SYS_sched_getattr writes at most size_of::<SchedAttr>() bytes into `attr`.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_sched_getattr,
                tid.0 as libc::pid_t,
                &mut attr as *mut SchedAttr,
                std::mem::size_of::<SchedAttr>() as u32,
                0u32,
            )
        };
        if rc != 0 {
            return Err(last_os_err());
        }
        Ok(UtilClamp { min: Some(attr.sched_util_min), max: Some(attr.sched_util_max) })
    }

    fn set_io_priority(pid: Pid, prio: IoPriorityClass) -> PalResult<()> {
        let encoded = match prio {
            IoPriorityClass::RealTime { level } => (IOPRIO_CLASS_RT << 13) | (level.min(7) as u32),
            IoPriorityClass::BestEffort { level } => (IOPRIO_CLASS_BE << 13) | (level.min(7) as u32),
            IoPriorityClass::Idle => IOPRIO_CLASS_IDLE << 13,
        };
        Self::set_io_priority_raw(pid, encoded as i32)
    }

    fn get_io_priority(pid: Pid) -> PalResult<i32> {
        // SAFETY: SYS_ioprio_get reads I/O priority for `pid`.
        let rc = unsafe { libc::syscall(libc::SYS_ioprio_get, IOPRIO_WHO_PROCESS, pid.0 as libc::c_int) };
        if rc < 0 { Err(last_os_err()) } else { Ok(rc as i32) }
    }

    fn set_io_priority_raw(pid: Pid, raw: i32) -> PalResult<()> {
        // SAFETY: SYS_ioprio_set with caller-provided ioprio bitmask.
        let rc = unsafe { libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, pid.0 as libc::c_int, raw as libc::c_int) };
        if rc == 0 { Ok(()) } else { Err(last_os_err()) }
    }

    fn set_deadline(tid: Tid, runtime_ns: u64, deadline_ns: u64, period_ns: u64, reset_on_fork: bool) -> PalResult<()> {
        const SCHED_FLAG_RESET_ON_FORK: u64 = 0x01;
        let attr = SchedAttr {
            size: std::mem::size_of::<SchedAttr>() as u32,
            sched_policy: libc::SCHED_DEADLINE as u32,
            sched_flags: if reset_on_fork { SCHED_FLAG_RESET_ON_FORK } else { 0 },
            sched_nice: 0,
            sched_priority: 0,
            sched_runtime: runtime_ns,
            sched_deadline: deadline_ns,
            sched_period: period_ns,
            sched_util_min: 0,
            sched_util_max: 0,
        };
        // SAFETY: SYS_sched_setattr with valid SchedAttr struct and size.
        let rc = unsafe { libc::syscall(libc::SYS_sched_setattr, tid.0 as libc::pid_t, &attr as *const SchedAttr, 0u32) };
        if rc == 0 { Ok(()) } else { Err(last_os_err()) }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct AllocatorControl;

impl AllocatorControlTrait for AllocatorControl {
    fn trim_heap() -> bool {
        #[cfg(target_env = "gnu")]
        {
            // SAFETY: glibc malloc_trim(0) releases free top-of-heap pages.
            unsafe { libc::malloc_trim(0) != 0 }
        }
        #[cfg(not(target_env = "gnu"))]
        {
            false
        }
    }

    fn tune_streaming_heap(mmap_threshold: usize, trim_threshold: usize) -> bool {
        #[cfg(target_env = "gnu")]
        {
            // SAFETY: glibc mallopt configures allocator thresholds.
            unsafe {
                let a = libc::mallopt(libc::M_MMAP_THRESHOLD, mmap_threshold.min(libc::c_int::MAX as usize) as libc::c_int);
                let b = libc::mallopt(libc::M_TRIM_THRESHOLD, trim_threshold.min(libc::c_int::MAX as usize) as libc::c_int);
                a != 0 && b != 0
            }
        }
        #[cfg(not(target_env = "gnu"))]
        {
            let _ = (mmap_threshold, trim_threshold);
            false
        }
    }
}

#[cfg(target_env = "gnu")]
type RlimitResource = libc::__rlimit_resource_t;
#[cfg(not(target_env = "gnu"))]
type RlimitResource = libc::c_int;

fn rlimit_resource(kind: ResourceKind) -> RlimitResource {
    match kind {
        ResourceKind::OpenFiles => libc::RLIMIT_NOFILE,
        ResourceKind::CoreSize => libc::RLIMIT_CORE,
        ResourceKind::RealtimePrio => libc::RLIMIT_RTPRIO,
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessHardening;

impl ProcessHardeningTrait for ProcessHardening {
    fn set_dumpable(dumpable: bool) -> PalResult<()> {
        // SAFETY: PR_SET_DUMPABLE accepts 0 or 1.
        if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, libc::c_ulong::from(u8::from(dumpable)), 0, 0, 0) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn is_dumpable() -> PalResult<bool> {
        // SAFETY: PR_GET_DUMPABLE returns 0, 1, 2, or -1 on error.
        let rc = unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) };
        if rc < 0 { Err(last_os_err()) } else { Ok(rc == 1) }
    }

    fn set_parent_death_signal(signal: Signal) -> PalResult<()> {
        // SAFETY: PR_SET_PDEATHSIG with valid signal number.
        if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, signal_to_raw(signal) as libc::c_ulong, 0, 0, 0) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn clear_parent_death_signal() -> PalResult<()> {
        // SAFETY: PR_SET_PDEATHSIG with 0 clears the parent-death signal.
        if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, 0 as libc::c_ulong, 0, 0, 0) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn mark_fds_cloexec_from(first_fd: u32) -> PalResult<()> {
        // SAFETY: SYS_close_range with CLOSE_RANGE_CLOEXEC marks fds >= first_fd without closing them.
        if unsafe { libc::syscall(libc::SYS_close_range, first_fd, u32::MAX, libc::CLOSE_RANGE_CLOEXEC) } == 0 {
            return Ok(());
        }
        let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        let top = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } == 0 && lim.rlim_max != libc::RLIM_INFINITY {
            lim.rlim_max.max(lim.rlim_cur).min(1 << 20)
        } else {
            1 << 20
        };
        for fd in first_fd as libc::c_int..top as libc::c_int {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            if flags >= 0 && (flags & libc::FD_CLOEXEC) == 0 && unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } != 0 {
                return Err(last_os_err());
            }
        }
        Ok(())
    }

    fn close_fds_from(first_fd: u32) -> PalResult<()> {
        // SAFETY: SYS_close_range closes fds >= first_fd.
        if unsafe { libc::syscall(libc::SYS_close_range, first_fd, u32::MAX, 0u32) } == 0 {
            return Ok(());
        }
        let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        let top = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } == 0 && lim.rlim_max != libc::RLIM_INFINITY {
            lim.rlim_max.max(lim.rlim_cur).min(1 << 20)
        } else {
            1 << 20
        };
        for fd in first_fd as libc::c_int..top as libc::c_int {
            unsafe { libc::close(fd) };
        }
        Ok(())
    }

    fn close_fds_from_except(first_fd: u32, keep_fd: u32) -> PalResult<()> {
        if keep_fd <= first_fd {
            return Self::close_fds_from(first_fd.max(keep_fd.saturating_add(1)));
        }
        // SAFETY: SYS_close_range closes [first_fd..keep_fd) and (keep_fd..=MAX].
        if unsafe { libc::syscall(libc::SYS_close_range, first_fd, keep_fd.saturating_sub(1), 0u32) } == 0
            && unsafe { libc::syscall(libc::SYS_close_range, keep_fd.saturating_add(1), u32::MAX, 0u32) } == 0
        {
            return Ok(());
        }
        let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        let top = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } == 0 && lim.rlim_max != libc::RLIM_INFINITY {
            lim.rlim_max.max(lim.rlim_cur).min(1 << 20)
        } else {
            1 << 20
        };
        for fd in first_fd as libc::c_int..top as libc::c_int {
            if fd as u32 != keep_fd {
                unsafe { libc::close(fd) };
            }
        }
        Ok(())
    }

    fn get_rlimit(kind: ResourceKind) -> PalResult<ResourceLimit> {
        let mut rl = std::mem::MaybeUninit::<libc::rlimit>::uninit();
        // SAFETY: getrlimit initializes rl.
        if unsafe { libc::getrlimit(rlimit_resource(kind), rl.as_mut_ptr()) } != 0 {
            return Err(last_os_err());
        }
        let rl = unsafe { rl.assume_init() };
        Ok(ResourceLimit { soft: rl.rlim_cur as u64, hard: rl.rlim_max as u64 })
    }

    fn set_rlimit(kind: ResourceKind, limit: ResourceLimit) -> PalResult<()> {
        let rl = libc::rlimit { rlim_cur: limit.soft as libc::rlim_t, rlim_max: limit.hard as libc::rlim_t };
        // SAFETY: setrlimit with initialized rlimit struct.
        if unsafe { libc::setrlimit(rlimit_resource(kind), &rl) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }
}

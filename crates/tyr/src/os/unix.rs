#![allow(unsafe_code)]

use std::io;

use super::{Priority, request_stop};

/// Above the 0 to 9 that some desktops give to audio helpers, and below the kernel's own
/// interrupt threads at 50, which deliver our packets.
#[cfg(target_os = "linux")]
const REALTIME_PRIORITY: libc::c_int = 10;

#[cfg(target_os = "linux")]
pub(super) fn set_priority(priority: Priority) -> io::Result<()> {
    let (policy, level, nice) = match priority {
        Priority::Realtime => (libc::SCHED_FIFO | libc::SCHED_RESET_ON_FORK, REALTIME_PRIORITY, 0),
        Priority::Normal => (libc::SCHED_OTHER, 0, 0),
        Priority::Low => (libc::SCHED_OTHER, 0, 10),
    };
    let param = libc::sched_param { sched_priority: level };
    // SAFETY: `param` is a valid pointer for the call, and 0 means the calling thread. On
    // Linux both calls act on a thread and not on the process, unlike what POSIX says.
    let ok = unsafe {
        libc::sched_setscheduler(0, policy, &param) == 0
            // Going back up from a nice level needs a privilege, so 0 is left alone.
            && (nice == 0 || libc::setpriority(libc::PRIO_PROCESS, 0, nice) == 0)
    };
    if ok { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[cfg(target_os = "macos")]
pub(super) fn set_priority(priority: Priority) -> io::Result<()> {
    let class = match priority {
        Priority::Realtime => libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
        Priority::Normal => libc::qos_class_t::QOS_CLASS_DEFAULT,
        Priority::Low => libc::qos_class_t::QOS_CLASS_UTILITY,
    };
    // SAFETY: takes two numbers and acts on the calling thread.
    match unsafe { libc::pthread_set_qos_class_self_np(class, 0) } {
        0 => Ok(()),
        error => Err(io::Error::from_raw_os_error(error)),
    }
}

pub(super) fn prepare_process() -> io::Result<()> {
    Ok(())
}

extern "C" fn on_signal(_: libc::c_int) {
    // One atomic store, which is allowed in a signal handler.
    request_stop();
}

pub(super) fn catch_stop_signals() -> io::Result<()> {
    // SIGHUP comes when the terminal window or the ssh connection closes.
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: `sigaction` is plain data for which all zeros is valid (no flags, an empty
        // mask). The handler has the signature that is expected without `SA_SIGINFO`, and it
        // is async-signal-safe.
        let result = unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
            // Interrupted system calls go on; threads notice the flag at their next timeout.
            action.sa_flags = libc::SA_RESTART;
            libc::sigaction(signal, &action, std::ptr::null_mut())
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

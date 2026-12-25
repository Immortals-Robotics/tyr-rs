#![allow(unsafe_code)]

use std::io;

use super::{Priority, stop_signal};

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
    // Not `sched_setscheduler`, which musl does not implement.
    // SAFETY: `param` is a valid pointer for the call, and `pthread_self` is always valid.
    match unsafe { libc::pthread_setschedparam(libc::pthread_self(), policy, &param) } {
        0 => {}
        error => return Err(io::Error::from_raw_os_error(error)),
    }
    // Going back up from a nice level needs a privilege, so 0 is left alone.
    // SAFETY: takes numbers. On Linux 0 is the calling thread and not the process, unlike what
    // POSIX says.
    if nice != 0 && unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, nice) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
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

extern "C" fn on_signal(signal: libc::c_int) {
    if stop_signal() {
        // SAFETY: takes a number, and is allowed in a signal handler, unlike `exit`.
        unsafe { libc::_exit(128 + signal) }
    }
}

pub(super) fn catch_stop_signals() -> io::Result<()> {
    // SIGHUP comes when the terminal window or the ssh connection closes.
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: `sigaction` is plain data for which all zeros is valid (no flags, an empty
        // mask). The handler has the signature that is expected without `SA_SIGINFO`, and it
        // is async-signal-safe.
        let result = unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            // `nohup` ignores it so that the process outlives the terminal.
            if signal == libc::SIGHUP
                && libc::sigaction(signal, std::ptr::null(), &mut action) == 0
                && action.sa_sigaction == libc::SIG_IGN
            {
                continue;
            }
            action = std::mem::zeroed();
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

#![allow(unsafe_code)]

use std::io;
use std::time::Duration;

use windows_sys::Win32::Media::{TIMERR_NOERROR, timeBeginPeriod};
use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};
use windows_sys::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetCurrentThread,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling,
    SetPriorityClass, SetProcessInformation, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL,
};
use windows_sys::core::BOOL;

use super::{Priority, request_stop};

fn check(result: BOOL) -> io::Result<()> {
    if result != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

pub(super) fn set_priority(priority: Priority) -> io::Result<()> {
    let level = match priority {
        Priority::Realtime => THREAD_PRIORITY_HIGHEST,
        Priority::Normal => THREAD_PRIORITY_NORMAL,
        Priority::Low => THREAD_PRIORITY_BELOW_NORMAL,
    };
    // SAFETY: takes a number and the pseudo handle of the calling thread, which is always valid.
    check(unsafe { SetThreadPriority(GetCurrentThread(), level) })
}

pub(super) fn prepare_process() -> io::Result<()> {
    // Never undone: the system does that when the process ends. Sleeps have a precise timer
    // of their own, but waits with a timeout go by this period.
    // SAFETY: takes a number.
    if unsafe { timeBeginPeriod(1) } != TIMERR_NOERROR {
        return Err(io::Error::other("the timer resolution of 1 ms was refused"));
    }
    // Control bits without state bits mean "never do this to us".
    let throttling = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        StateMask: 0,
    };
    // SAFETY: the pointer and the size describe `throttling`, the struct that belongs to
    // `ProcessPowerThrottling`, and the pseudo handle of this process is always valid.
    check(unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw const throttling).cast(),
            size_of_val(&throttling) as u32,
        )
    })?;
    // SAFETY: takes a number and the pseudo handle of this process.
    check(unsafe { SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS) })
}

/// Windows calls this on a thread of its own.
unsafe extern "system" fn on_control(event: u32) -> BOOL {
    request_stop();
    if event != CTRL_C_EVENT && event != CTRL_BREAK_EVENT {
        // The window was closed or the user logs off: Windows ends the process as soon as
        // this returns. Waiting leaves `main` its time for the final halt; when `main`
        // returns first, the process ends with it.
        std::thread::sleep(Duration::from_secs(10));
    }
    1
}

pub(super) fn catch_stop_signals() -> io::Result<()> {
    // SAFETY: the handler has the required signature and lives as long as the process.
    check(unsafe { SetConsoleCtrlHandler(Some(on_control), 1) })
}

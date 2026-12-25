#![allow(unsafe_code)]

use std::io;
use std::time::Duration;

use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;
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

use super::{Priority, stop_signal};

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
    let timer = match unsafe { timeBeginPeriod(1) } {
        TIMERR_NOERROR => Ok(()),
        _ => Err(io::Error::other("the timer resolution of 1 ms was refused")),
    };
    let speed = never_throttle(PROCESS_POWER_THROTTLING_EXECUTION_SPEED);
    // Windows 10 does not know this one, and does not do what it prevents.
    let resolution = never_throttle(PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION)
        .or_else(|error| if is_unknown(&error) { Ok(()) } else { Err(error) });
    // SAFETY: takes a number and the pseudo handle of this process, which is always valid.
    let class = check(unsafe { SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS) });
    timer.and(speed).and(resolution).and(class)
}

fn is_unknown(error: &io::Error) -> bool {
    error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32)
}

/// One control bit per call: a call with a bit that the system does not know changes nothing.
fn never_throttle(what: u32) -> io::Result<()> {
    // A control bit without its state bit means "never do this to us".
    let throttling = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: what,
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
    })
}

/// Windows calls this on a thread of its own.
unsafe extern "system" fn on_control(event: u32) -> BOOL {
    if stop_signal() {
        // The next handler is the system's, which ends the process.
        return 0;
    }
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

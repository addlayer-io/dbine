//! The release exe is a GUI program, so it has no console of its own. Run
//! from a terminal (through `bin\dbine.cmd`), `dbine <command>` attaches to
//! the terminal's console so what it prints shows there. A handle the shell
//! already gave it (a redirect, a pipe) is never replaced.

use std::os::windows::io::IntoRawHandle;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Console::{
    AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE, STD_HANDLE,
    STD_OUTPUT_HANDLE,
};

/// No usable handle (null or invalid) for `which`.
fn missing(which: STD_HANDLE) -> bool {
    // SAFETY: GetStdHandle only reads this process's standard handle table.
    unsafe { GetStdHandle(which) }.is_err()
}

pub(crate) fn attach() {
    let wanted: Vec<STD_HANDLE> = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
        .into_iter()
        .filter(|h| missing(*h))
        .collect();
    if wanted.is_empty() {
        return;
    }
    // SAFETY: attaching to the parent's console has no memory preconditions;
    // it fails harmlessly when there is no parent console or one is attached.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    for which in wanted {
        if !missing(which) {
            continue;
        }
        // Still none: the console's output buffer itself, kept open for the
        // whole run (the process owns the handle from here on).
        let Ok(console) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("CONOUT$")
        else {
            return;
        };
        let handle = HANDLE(console.into_raw_handle());
        // SAFETY: `handle` is a valid console handle this process now owns
        // for the rest of its life.
        let _ = unsafe { SetStdHandle(which, handle) };
    }
}

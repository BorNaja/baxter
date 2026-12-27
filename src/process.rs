//! Starting other programs from a GUI.

use std::process::Command;

/// Keep Windows from opening a console window for `command`, as it does for a console
/// program that is started by one without a console. Does nothing elsewhere.
pub fn hide_console(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

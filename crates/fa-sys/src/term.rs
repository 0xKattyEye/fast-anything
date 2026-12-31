//! The terminal: its size, its colors, single keys and Ctrl+C.
#![allow(unsafe_code)]

use std::io::Read as _;

/// Columns and rows of the terminal behind the standard output, or behind the standard error.
pub fn size() -> Option<(usize, usize)> {
    os::size().filter(|(columns, rows)| *columns > 0 && *rows > 0)
}

/// Makes the terminal understand colors and cursor moves. False when it cannot.
pub fn styled() -> bool {
    os::styled()
}

/// From now on Ctrl+C, and a closed terminal, cancel the work of this process instead of ending it. What it
/// started is then stopped in order.
pub fn stop_on_ctrl_c() {
    os::stop_on_ctrl_c();
}

/// While it lives, each key arrives at once and is not shown.
#[derive(Debug)]
pub struct Keys {
    _mode: os::Mode,
}

impl Keys {
    /// Keys typed before are forgotten: they answered nothing.
    pub fn start() -> std::io::Result<Keys> {
        os::raw().map(|_mode| Keys { _mode })
    }

    /// Waits for a key, or for a piece of pasted text. Empty when the input has ended.
    pub fn read(&mut self) -> std::io::Result<String> {
        let mut bytes = [0; 4096];
        let mut used = 0;
        loop {
            let count = std::io::stdin().read(&mut bytes[used..])?;
            used += count;
            match std::str::from_utf8(&bytes[..used]) {
                Ok(text) => return Ok(text.to_string()),
                // The rest of a character is still on its way.
                Err(error) if error.error_len().is_none() && count > 0 && used < bytes.len() => {}
                Err(_) => return Ok(String::from_utf8_lossy(&bytes[..used]).into_owned()),
            }
        }
    }
}

#[cfg(windows)]
mod os {
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFO, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
        ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, FlushConsoleInputBuffer, GetConsoleMode,
        GetConsoleScreenBufferInfo, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        SetConsoleCtrlHandler, SetConsoleMode,
    };
    use windows_sys::core::BOOL;

    fn handle(which: STD_HANDLE) -> Option<HANDLE> {
        // SAFETY: it takes a number and returns a handle that this process does not have to close.
        let handle = unsafe { GetStdHandle(which) };
        (!handle.is_null() && handle != INVALID_HANDLE_VALUE).then_some(handle)
    }

    fn mode(handle: HANDLE) -> Option<u32> {
        let mut mode = 0;
        // SAFETY: `mode` is a live local. The call fails on a handle that is not a console.
        (unsafe { GetConsoleMode(handle, &raw mut mode) } != 0).then_some(mode)
    }

    pub fn size() -> Option<(usize, usize)> {
        [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].into_iter().filter_map(handle).find_map(|handle| {
            let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
            // SAFETY: `info` is a live local of the type the call fills in.
            if unsafe { GetConsoleScreenBufferInfo(handle, &raw mut info) } == 0 {
                return None;
            }
            let window = info.srWindow;
            let span = |from: i16, to: i16| usize::try_from(i32::from(to) - i32::from(from) + 1).ok();
            Some((span(window.Left, window.Right)?, span(window.Top, window.Bottom)?))
        })
    }

    pub fn styled() -> bool {
        let set = |which| {
            let handle = handle(which)?;
            let mode = mode(handle)?;
            // SAFETY: the handle is a console, as reading its mode has shown.
            Some(unsafe { SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) } != 0)
        };
        set(STD_ERROR_HANDLE);
        set(STD_OUTPUT_HANDLE).unwrap_or(false)
    }

    unsafe extern "system" fn stop(_event: u32) -> BOOL {
        crate::proc::cancel_worker();
        1
    }

    pub fn stop_on_ctrl_c() {
        // SAFETY: the handler lives as long as the program and only sets an atomic flag.
        unsafe { SetConsoleCtrlHandler(Some(stop), 1) };
    }

    #[derive(Debug)]
    pub struct Mode(usize, u32);

    pub fn raw() -> std::io::Result<Mode> {
        let input = handle(STD_INPUT_HANDLE).ok_or_else(std::io::Error::last_os_error)?;
        let before = mode(input).ok_or_else(std::io::Error::last_os_error)?;
        let raw = before & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT);
        // SAFETY: the handle is a console, as reading its mode has shown.
        unsafe {
            FlushConsoleInputBuffer(input);
            if SetConsoleMode(input, raw | ENABLE_VIRTUAL_TERMINAL_INPUT) == 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(Mode(input as usize, before))
    }

    impl Drop for Mode {
        fn drop(&mut self) {
            // SAFETY: the standard input handle stays valid for the whole program.
            unsafe { SetConsoleMode(self.0 as HANDLE, self.1) };
        }
    }
}

#[cfg(unix)]
mod os {
    pub fn size() -> Option<(usize, usize)> {
        [libc::STDOUT_FILENO, libc::STDERR_FILENO].into_iter().find_map(|fd| {
            // SAFETY: zeroes are a valid `winsize`, and the call fails on anything but a terminal.
            let mut size: libc::winsize = unsafe { std::mem::zeroed() };
            let done = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &raw mut size) };
            (done == 0).then_some((usize::from(size.ws_col), usize::from(size.ws_row)))
        })
    }

    pub fn styled() -> bool {
        true
    }

    extern "C" fn stop(_signal: libc::c_int) {
        crate::proc::cancel_worker();
    }

    pub fn stop_on_ctrl_c() {
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: zeroes are a valid `sigaction`. The handler only sets an atomic flag.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = stop as *const () as usize;
                action.sa_flags = libc::SA_RESTART;
                libc::sigaction(signal, &raw const action, std::ptr::null_mut());
            }
        }
    }

    pub struct Mode(libc::termios);

    impl std::fmt::Debug for Mode {
        fn fmt(&self, out: &mut std::fmt::Formatter) -> std::fmt::Result {
            out.write_str("Mode")
        }
    }

    pub fn raw() -> std::io::Result<Mode> {
        // SAFETY: zeroes are a valid `termios`, which the first call fills in.
        unsafe {
            let mut before: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &raw mut before) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let mut raw = before;
            raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN);
            raw.c_iflag &= !(libc::ICRNL | libc::IXON);
            raw.c_cc[libc::VMIN] = 1;
            raw.c_cc[libc::VTIME] = 0;
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &raw const raw) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Mode(before))
        }
    }

    impl Drop for Mode {
        fn drop(&mut self) {
            // SAFETY: the settings are the ones this terminal had.
            unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &raw const self.0) };
        }
    }
}

//! Runs a part of `fast` in a process of its own: one JSON request in, one JSON answer out, and what it is
//! doing on the way. Closing its input stops it with everything it started.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::Progress;

/// The words of a stopped operation, wherever it was stopped.
pub const STOPPED: &str = "Stopped.";

/// Runs project code: measures a command, compares two copies, and the like.
pub fn engine<T: DeserializeOwned>(request: &Value, progress: Progress) -> Result<T> {
    let mut command = this(&[fa_worker::ENGINE, "--supervised"])?;
    // `node --test` and a Git hook tell the programs they start where to report and which repository to
    // use. The commands in a private copy are runs of their own.
    for (name, _) in std::env::vars_os() {
        let text = name.to_string_lossy();
        if text.eq_ignore_ascii_case("NODE_TEST_CONTEXT") || crate::git::redirects(&text) {
            command.env_remove(&name);
        }
    }
    if let Some(state) = request["state"].as_str() {
        // npm writes a log for every run. It must not show up among the files the command wrote.
        let logs = Path::new(state).join("npm-logs");
        std::fs::create_dir_all(&logs)?;
        command.env("npm_config_logs_dir", logs);
        command.env("npm_config_logs_max", "0").env("npm_config_update_notifier", "false");
    }
    ask(command, request, progress, &fa_sys::proc::cancelled)
}

/// This program again, with other arguments and no window of its own.
pub fn this(args: &[&str]) -> Result<Command> {
    let mut command = Command::new(std::env::current_exe().context("Cannot find the program fast itself")?);
    command.args(args);
    // Ctrl+C is for the first process, which stops this one in order.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    Ok(command)
}

/// Sends `request`, passes on each step and waits for the answer. `stopped` is asked all the time.
pub fn ask<T: DeserializeOwned>(
    mut command: Command,
    request: &Value,
    progress: Progress,
    stopped: &dyn Fn() -> bool,
) -> Result<T> {
    if stopped() {
        bail!(STOPPED);
    }
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut input = child.stdin.take();
    let (output, steps) = (child.stdout.take(), child.stderr.take());
    if let Some(input) = &mut input {
        // It may have ended already. Its answer says why.
        let _ = writeln!(input, "{request}").and_then(|()| input.flush());
    }
    let answer = std::thread::spawn(move || {
        let mut text = Vec::new();
        output.map(|mut output| output.read_to_end(&mut text)).transpose().map(|_| text)
    });
    let (send, lines) = channel();
    std::thread::spawn(move || {
        for line in steps.into_iter().flat_map(|steps| BufReader::new(steps).split(b'\n')).map_while(Result::ok) {
            if send.send(String::from_utf8_lossy(&line).into_owned()).is_err() {
                break;
            }
        }
    });
    let mut last = String::new();
    loop {
        if input.is_some() && stopped() {
            input = None;
        }
        match lines.recv_timeout(Duration::from_millis(50)) {
            Ok(line) => {
                match serde_json::from_str::<Value>(&line).ok().and_then(|v| Some(v["step"].as_str()?.to_string())) {
                    Some(step) => progress(&crate::words::clean(&step)),
                    None if last.len() < 2000 => last.extend(["\n", line.trim_end()]),
                    None => {}
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    drop(input);
    let status = child.wait()?;
    let text = answer.join().map_err(|_| anyhow!("Lost the answer of the engine."))??;
    if stopped() {
        bail!(STOPPED);
    }
    let Ok(value) = serde_json::from_slice::<Value>(&text) else {
        bail!("The engine ended without an answer ({status}). {}", crate::words::clean(last.trim()));
    };
    if let Some(error) = value["error"].as_str() {
        bail!("{}", crate::words::clean(error));
    }
    serde_json::from_value(value).context("Cannot read the answer of the engine")
}

//! External tool invocation behind a trait, so packaging steps can be tested
//! without the macOS tools they drive.

use std::ffi::OsString;
use std::process::Command;

use anyhow::{Context, Result, bail};

pub type Cmd = Vec<OsString>;

/// Builds a command line from strings and paths.
macro_rules! cmd {
    ($($arg:expr),* $(,)?) => { vec![$(::std::ffi::OsString::from($arg)),*] };
}
pub(crate) use cmd;

pub trait Shell {
    /// Runs a command with inherited output, failing on a non-zero exit status.
    fn run(&mut self, command: Cmd) -> Result<()>;
    /// Runs a command and returns its standard output.
    fn output(&mut self, command: Cmd) -> Result<String>;
}

/// Runs commands on the host.
pub struct System;

fn describe(command: &Cmd) -> String {
    command.iter().map(|arg| arg.to_string_lossy()).collect::<Vec<_>>().join(" ")
}

impl Shell for System {
    fn run(&mut self, command: Cmd) -> Result<()> {
        let status = Command::new(&command[0])
            .args(&command[1..])
            .status()
            .with_context(|| format!("Could not start {}", describe(&command)))?;
        if !status.success() {
            bail!("{} failed with {status}", describe(&command));
        }
        Ok(())
    }

    fn output(&mut self, command: Cmd) -> Result<String> {
        let output = Command::new(&command[0])
            .args(&command[1..])
            .output()
            .with_context(|| format!("Could not start {}", describe(&command)))?;
        if !output.status.success() {
            bail!(
                "{} failed with {}: {}",
                describe(&command),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        String::from_utf8(output.stdout).context("Command output is not UTF-8")
    }
}

/// Records every command and answers it with a test-supplied handler.
#[cfg(test)]
pub struct Fake<F> {
    pub commands: Vec<Vec<String>>,
    handler: F,
}

#[cfg(test)]
impl<F: FnMut(&[String]) -> Result<String>> Fake<F> {
    pub fn new(handler: F) -> Self {
        Self { commands: Vec::new(), handler }
    }
}

#[cfg(test)]
impl<F: FnMut(&[String]) -> Result<String>> Shell for Fake<F> {
    fn run(&mut self, command: Cmd) -> Result<()> {
        self.output(command).map(drop)
    }

    fn output(&mut self, command: Cmd) -> Result<String> {
        let command: Vec<String> =
            command.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
        self.commands.push(command.clone());
        (self.handler)(&command)
    }
}

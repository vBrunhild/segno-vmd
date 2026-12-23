use std::fmt;
use std::io;
use std::process::{Command, ExitStatus, Output};

pub fn run(command: &mut Command) -> Result<Vec<u8>, ToolError> {
    let output = command.output().map_err(ToolError::Run)?;

    successful_output(output)
}

pub fn successful_output(output: Output) -> Result<Vec<u8>, ToolError> {
    if !output.status.success() {
        return Err(ToolError::Exit {
            status: output.status,
            message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }

    Ok(output.stdout)
}

#[derive(Debug)]
pub enum ToolError {
    Run(io::Error),
    Exit { status: ExitStatus, message: String },
}

impl fmt::Display for ToolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Run(error) => error.fmt(formatter),
            Self::Exit { status, message } => write!(formatter, "{status}: {message}"),
        }
    }
}

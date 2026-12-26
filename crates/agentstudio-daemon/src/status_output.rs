//! The daemon's status lines on standard error.
use std::{fmt::Arguments, io::Write};

/// Writes one status line. The daemon keeps serving when nobody reads its standard error any more, so a
/// failed write is dropped; `eprintln!` would end the process.
pub fn write_status_line(line: Arguments<'_>) {
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

/// `eprintln!` for a status line, through [`write_status_line`].
#[macro_export]
macro_rules! status_line {
    ($($argument:tt)*) => {
        $crate::status_output::write_status_line(format_args!($($argument)*))
    };
}

#[cfg(test)]
#[path = "status_output_test.rs"]
mod tests;

// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

//! Tests go in the `test_awk/` submodule for their topic, not in this file.
//! Feel free to create new files if needed.

use crate::ucmd;

mod arrays;
mod builtins;
mod cli;
mod concurrency;
mod control_flow;
mod diagnostics;
mod expressions;
mod fields;
mod functions;
mod modes;
mod output;
mod printf;
mod records;
mod regex;
mod rules;
mod string_functions;
mod syntax;

fn check_begin(options: &[&str], cases: &[(&str, &str)]) {
    for (body, expected) in cases {
        ucmd()
            .args(options)
            .arg(format!("BEGIN {{ {body} }}"))
            .succeeds()
            .stdout_only(format!("{expected}\n"));
    }
}

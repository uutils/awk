// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use crate::ucmd;

#[test]
fn function_name_as_variable_is_an_error() {
    ucmd()
        .arg("BEGIN { g[1] = 1 } function g() { }")
        .fails_with_code(1)
        .stderr_contains("function `g' called with space between name and `(',")
        .stderr_contains("used as a variable or an array");
    ucmd()
        .arg("function h(h) { } BEGIN { }")
        .fails_with_code(1)
        .stderr_contains("function `h': cannot use function name as parameter name");
    ucmd()
        .arg("function f() { return 1 } BEGIN { f = 2; print f }")
        .fails_with_code(1)
        .stderr_contains("function `f'")
        .stderr_contains("used as a variable or an array");
    ucmd()
        .arg("function f(a) { a() } BEGIN { f(1) }")
        .fails_with_code(1)
        .stderr_contains("attempt to use non-function `a' in function call");
}

/// A parameter may shadow another function's name when used as a value (gawk
/// accepts this); calling that parameter as a function is still an error.
#[test]
fn parameter_may_shadow_another_function_name() {
    ucmd()
        .arg("function f() { return 1 } function g(f) { return f + 1 } BEGIN { print g(2) }")
        .succeeds()
        .stdout_only("3\n");
    ucmd()
        .arg("function abc() { return 1 } function X(abc) { print abc } BEGIN { X(2) }")
        .succeeds()
        .stdout_only("2\n");
    ucmd()
        .arg("function abc() { return 1 } function X(abc) { abc() } BEGIN { X(2) }")
        .fails_with_code(1)
        .stderr_contains("attempt to use non-function `abc' in function call");
}

#[test]
fn user_functions_fib() {
    ucmd()
        .arg(
            "function fib(n) { if (n <= 1) return n; return fib(n - 1) + fib(n - 2) } \
             BEGIN { for (i = 0; i < 10; i++) print fib(i) }",
        )
        .succeeds()
        .stdout_only("0\n1\n1\n2\n3\n5\n8\n13\n21\n34\n");
}

#[test]
fn function_parameter_simple_assignment_persists() {
    ucmd()
        .arg("function f(a) { a = 5; return a } BEGIN { print f(1) }")
        .succeeds()
        .stdout_is("5\n");
}

#[test]
fn function_parameter_compound_assignment_persists() {
    ucmd()
        .arg("function f(a) { a += 5; return a } BEGIN { print f(10) }")
        .succeeds()
        .stdout_is("15\n");
}

#[test]
fn chained_assignment_through_a_parameter_propagates_value() {
    ucmd()
        .arg("function f(   a, b) { b = (a = 5); return a + b } BEGIN { print f() }")
        .succeeds()
        .stdout_is("10\n");
}

#[test]
fn function_parameter_array_assignment_persists() {
    ucmd()
        .arg("function f(a) { a[1][2] = 5; return a[1][2] } BEGIN { print f(x) }")
        .succeeds()
        .stdout_is("5\n");
}

#[test]
fn function_parameter_compound_array_assignment_persists() {
    ucmd()
        .arg("function f(a) { a[1][2] += 5; return a[1][2] } BEGIN { print f(x) }")
        .succeeds()
        .stdout_is("5\n");
}

#[test]
fn chained_array_assignment_through_a_parameter_propagates_value() {
    ucmd()
        .arg(
            "function f(   a, b) { b[1][2] = (a[1][2] = 5); return a[1][2] + b[1][2] } \
             BEGIN { print f() }",
        )
        .succeeds()
        .stdout_is("10\n");
}

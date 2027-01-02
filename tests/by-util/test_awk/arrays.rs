// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use crate::ucmd;

#[test]
fn array_single_index_get_set() {
    ucmd()
        .arg("BEGIN { a[1] = 42; print a[1] }")
        .succeeds()
        .stdout_only("42\n");
}

#[test]
fn array_string_index() {
    ucmd()
        .arg(r#"BEGIN { a["foo"] = "bar"; print a["foo"] }"#)
        .succeeds()
        .stdout_only("bar\n");
}

#[test]
fn array_unset_element_prints_empty() {
    ucmd()
        .arg("BEGIN { print a[1]; print \"x\" }")
        .succeeds()
        .stdout_only("\nx\n");
}

#[test]
fn array_prefix_increment() {
    ucmd()
        .arg("BEGIN { ++a[1]; print a[1] }")
        .succeeds()
        .stdout_only("1\n");
}

#[test]
fn array_add_assign() {
    ucmd()
        .arg("BEGIN { a[1] = 10; a[1] += 5; print a[1] }")
        .succeeds()
        .stdout_only("15\n");
}

#[test]
fn array_multi_index_uses_subsep() {
    // Multidimensional `a[i,j]` is stored under key i SUBSEP j (default SUBSEP = "\034").
    ucmd()
        .arg("BEGIN { a[1, 2] = 9; print a[1, 2] }")
        .succeeds()
        .stdout_only("9\n");
}

#[test]
fn array_independent_keys() {
    ucmd()
        .arg("BEGIN { a[1] = 1; a[2] = 2; print a[1], a[2] }")
        .succeeds()
        .stdout_only("1 2\n");
}

#[test]
fn array_overwrite_element() {
    ucmd()
        .arg("BEGIN { a[1] = 1; a[1] = 2; print a[1] }")
        .succeeds()
        .stdout_only("2\n");
}

#[test]
fn array_fn_passing() {
    ucmd().arg(
        "function f(x, y) { print isarray(x); x[2]++ } BEGIN { a[2] = 1; f(a); f(a); print a[2]; }",
    ).succeeds().stdout_only("1\n1\n3\n");
}

#[test]
fn mdim_array_basic() {
    ucmd()
        .arg(r#"BEGIN { print a[1,4][1,"foo"][2,2,1] = 1; print a[1,4][1,"foo"][2,2,1] }"#)
        .succeeds()
        .stdout_only("1\n1\n");
}

#[test]
fn mdim_array_passing() {
    ucmd()
        .arg(
            r#"function f(x, y) { print isarray(x); x[1,4][1,"foo"][2,2,1]++; }
               BEGIN { print a[1,4][1,"foo"][2,2,1] = 1; f(a); print a[1,4][1,"foo"][2,2,1] }"#,
        )
        .succeeds()
        .stdout_only("1\n1\n2\n");
}

#[test]
fn mdim_in_array() {
    ucmd()
        .arg(
            r#"BEGIN { a[1, 2][2 + 1, "4"][5, 6][7] = 3; print (1, 2) in a, (3, "4") in a[1, 2], \
                            (5, 6) in a[1, 2][3, 4], 7 in a[1, 2][3, 4][5, 6], 2 in a[1, 2] }"#,
        )
        .succeeds()
        .stdout_is("1 1 1 1 0\n");
}

#[test]
fn test_referencing_an_element_creates_it() {
    // POSIX: a reference to a nonexistent element creates it.
    ucmd()
        .arg(r#"BEGIN { x[1]; y = a["k"] a["j"]; print length(x), (1 in x), length(a), ("z" in a) }"#)
        .succeeds()
        .stdout_only("1 1 2 0\n");
}

#[test]
fn assigning_a_scalar_to_an_array_is_fatal() {
    for program in [
        r#"BEGIN { x[1] = 1; x = 2; print "alive" }"#,
        r#"BEGIN { x["a"]; x = "s"; print "alive" }"#,
    ] {
        ucmd()
            .arg(program)
            .fails_with_code(2)
            .stdout_is("")
            .stderr_contains("Attempted to use an array as a scalar value!");
    }
}

#[test]
fn for_in_visits_each_key_once() {
    ucmd()
        .arg(r#"BEGIN { a["x"] = 1; a[2] = 2; for (k in a) n++; print n }"#)
        .succeeds()
        .stdout_only("2\n");
    ucmd()
        .arg(r"BEGIN { a[1] = 5; a[2] = 6; for (k in a) s += a[k]; print s }")
        .succeeds()
        .stdout_only("11\n");
}

#[test]
fn for_in_in_a_rule_visits_each_key_whatever_the_record() {
    ucmd()
        .arg(r"{ a[1]; a[2]; a[3]; for (k in a) n++; print n }")
        .pipe_in("2\n")
        .succeeds()
        .stdout_only("3\n");
}

#[test]
fn for_in_over_an_array_never_assigned_runs_zero_times() {
    ucmd()
        .arg(r#"BEGIN { for (k in a) print "never"; print length(a) }"#)
        .succeeds()
        .stdout_only("0\n");
}

#[test]
fn for_in_key_is_a_string() {
    ucmd()
        .arg(r#"BEGIN { a["x"] = 1; for (k in a) print (k == "x"), (k == 1), typeof(k) }"#)
        .succeeds()
        .stdout_only("1 0 string\n");
}

#[test]
fn for_in_walks_a_snapshot_of_the_keys() {
    // Deleting or adding elements in the body does not change the keys visited.
    ucmd()
        .arg(r"BEGIN { a[1] = 1; a[2] = 2; for (k in a) { delete a[2]; n++ } print n }")
        .succeeds()
        .stdout_only("2\n");
    ucmd()
        .arg(r"BEGIN { a[1] = 1; for (k in a) { a[k + 1] = 1; n++ } print n, length(a) }")
        .succeeds()
        .stdout_only("1 2\n");
}

#[test]
fn for_in_supports_break_and_continue() {
    ucmd()
        .arg(r"BEGIN { a[1]; a[2]; a[3]; for (k in a) { if (k == 2) continue; n++; break } print n }")
        .succeeds()
        .stdout_only("1\n");
    ucmd()
        .arg(r"BEGIN { for (i = 1; i <= 4; i++) a[i]; for (k in a) { if (k % 2) continue; s += k } print s }")
        .succeeds()
        .stdout_only("6\n");
}

#[test]
fn nested_for_in_loops_over_the_same_array() {
    ucmd()
        .arg(r"BEGIN { a[1]; a[2]; for (k in a) for (j in a) n++; print n }")
        .succeeds()
        .stdout_only("4\n");
}

#[test]
fn for_in_over_an_array_parameter_and_a_subscripted_array() {
    ucmd()
        .arg(r#"function f(arr, t) { for (k in arr) t = t k; return t } BEGIN { b[7]; print f(b, "x") }"#)
        .succeeds()
        .stdout_only("x7\n");
    ucmd()
        .arg(r#"BEGIN { a[1][2] = 3; for (k in a[1]) print "k=" k }"#)
        .succeeds()
        .stdout_only("k=2\n");
}

#[test]
fn for_in_over_a_scalar_is_fatal() {
    ucmd()
        .arg("BEGIN { a = 1; for (k in a) print k }")
        .fails_with_code(2)
        .no_stdout()
        .stderr_contains("scalar");
}

// Using the value of an element makes it a scalar, as it does for a variable.
#[test]
fn reading_an_array_element_makes_it_a_scalar() {
    for read in [
        "a[1]",
        "k = a[1]",
        "k = a[1] \"\"",
        "k = a[1] + 2",
        "if (a[1]) k = 1",
        "b[a[1]]",
        "a[2] = a[1]",
        "k = substr(a[1], 1)",
    ] {
        ucmd()
            .arg(format!("BEGIN {{ {read}; print typeof(a[1]) }}"))
            .succeeds()
            .stdout_only("unassigned\n");
    }
    ucmd()
        .arg("BEGIN { k = a[1]; a[1][2] = 3 }")
        .fails_with_code(2)
        .no_stdout()
        .stderr_contains("fatal: ");
}

#[test]
fn passing_an_array_element_leaves_it_untyped() {
    for call in ["typeof(a[1])", "isarray(a[1])", "length(a[1])", "f(a[1])"] {
        ucmd()
            .arg(format!(
                "function f(x) {{ }} BEGIN {{ k = {call}; print typeof(a[1]); a[1][2] = 3; print typeof(a[1]) }}"
            ))
            .succeeds()
            .stdout_only("untyped\narray\n");
    }
}

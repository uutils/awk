// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

use super::check_begin;
use crate::ucmd;

#[test]
fn match_sets_rstart_and_rlength() {
    check_begin(
        &[],
        &[
            (r#"print match("foobar", "o+"), RSTART, RLENGTH"#, "2 2 2"),
            (r#"print match("foobar", /o+/), RSTART, RLENGTH"#, "2 2 2"),
            (r#"print match("foobar", /z/), RSTART, RLENGTH"#, "0 0 -1"),
            (r#"print match("foobar", ""), RSTART, RLENGTH"#, "1 1 0"),
            (r#"print match("", ""), RSTART, RLENGTH"#, "1 1 0"),
            (r#"print match("", "a"), RSTART, RLENGTH"#, "0 0 -1"),
            (r#"print match("abc", /$/), RSTART, RLENGTH"#, "4 4 0"),
            (r#"print match("abc", /x*$/), RSTART, RLENGTH"#, "4 4 0"),
            (
                r#"print match("xabcab", /ab|abc/), RSTART, RLENGTH"#,
                "2 2 3",
            ),
            (
                r#"print match("a\nb", /^b/), match("a\nb", /a$/), match("a\nb", /a.b/)"#,
                "0 0 1",
            ),
            (r#"print match("a\0b", "\0"), RSTART, RLENGTH"#, "2 2 1"),
            (
                r#"match("a", "a"); print typeof(RSTART), typeof(RLENGTH), typeof(match("a", "a"))"#,
                "number number number",
            ),
        ],
    );
}

#[test]
fn match_takes_the_value_of_its_arguments() {
    check_begin(
        &[],
        &[
            (r"print match(12345, 34), RSTART, RLENGTH", "3 3 2"),
            (r"x = 1e6; print match(x, /0+/), RLENGTH", "2 6"),
            (r#"print match("abc", u), RSTART, RLENGTH"#, "1 1 0"),
            (r"print match(u, /^$/), RSTART, RLENGTH", "1 1 0"),
            (r#"x = "aab"; print match(x, x = "b"), RSTART"#, "3 3"),
            (r#"r = "b"; print match("abb", r r), RLENGTH"#, "2 2"),
            (r#"NF = 3; print match(NF, 3), match("abc", NF)"#, "1 0"),
            (r#"r = @/o+/; print match("foo", r), RLENGTH"#, "2 2"),
            (r#"print match("foo", @/o/)"#, "2"),
            (r#"print match("a.b", "\\."), match("a.b", /\./)"#, "2 2"),
            (
                r#"print match("ab\\cd", /\\/), match("ab\\cd", "\\\\")"#,
                "3 3",
            ),
            (r#"print match("a/b", /\//), match("a/b", "/")"#, "2 2"),
        ],
    );
}

#[test]
fn match_regex_literal_is_only_the_pattern_on_its_own() {
    for (program, expected) in [
        ("{ print match(\"abar\", /bar/) }", "2\n"),
        ("{ print match(\"a1\", (/bar/)) }", "2\n"),
        ("{ print match(\"a1\", 1 ? /bar/ : 0) }", "2\n"),
        ("{ print match(\"a0\", !/bar/) }", "2\n"),
    ] {
        ucmd()
            .arg(program)
            .pipe_in("foo bar\n")
            .succeeds()
            .stdout_only(expected);
    }
}

#[test]
fn match_side_effects_follow_evaluation_order() {
    check_begin(
        &[],
        &[
            (
                r#"RSTART = match("xxab", "ab"); print RSTART, RLENGTH"#,
                "3 2",
            ),
            (r#"print match("ab", "b") RSTART"#, "22"),
            (
                r#"RSTART = 7; print RSTART match("ab", "a"); print RSTART, match("ab", "b"), RSTART"#,
                "71\n1 2 2",
            ),
            (
                r#"RLENGTH = 5; print RLENGTH - match("zz", "b"), RLENGTH"#,
                "5 -1",
            ),
            (
                r#"while (match(s = s "x", /^x{1,3}$/)) n++; print n, RSTART, RLENGTH"#,
                "3 0 -1",
            ),
        ],
    );
}

#[test]
fn match_works_with_the_record_and_substr() {
    for (program, expected) in [
        (
            "match($0, /b.r/) { print substr($0, RSTART, RLENGTH) }",
            "bar\n",
        ),
        ("{ $3 = \"abc\"; print match($0, $3), RSTART }", "9 9\n"),
        ("END { print match($0, \"bar\"), RLENGTH }", "5 3\n"),
    ] {
        ucmd()
            .arg(program)
            .pipe_in("foo bar 10\n")
            .succeeds()
            .stdout_only(expected);
    }
}

#[test]
fn invalid_match_calls_fail() {
    let array_as_scalar = "Attempted to use an array as a scalar value!";
    for (body, stderr) in [
        (
            r#"match("abc", "b", a)"#,
            "accepts up to 2 arguments, but 3 were provided",
        ),
        (r#"a[1]; match(a, "b")"#, array_as_scalar),
        (r#"a[1]; match("b", a)"#, array_as_scalar),
        (r#"a[1][1]; match(a[1], "b")"#, array_as_scalar),
        (r#"a[1][1]; match("b", a[1])"#, array_as_scalar),
        (r#"match("b", "(")"#, "unbalanced ("),
        (r#"match("b", "[")"#, "unbalanced ["),
    ] {
        ucmd()
            .arg(format!("BEGIN {{ {body}; print \"not reached\" }}"))
            .env("UUTILS_DIAG", "always")
            .fails_with_code(2)
            .no_stdout()
            .stderr_contains(stderr)
            .stderr_does_not_contain("panicked");
    }
}

#[test]
fn match_honors_ignorecase() {
    check_begin(
        &[],
        &[
            (
                r#"IGNORECASE = 1; print match("fOO", /oo/), match("fOO", "oo"), RLENGTH"#,
                "2 2 2",
            ),
            (
                r#"for (i = 0; i < 4; i++) { IGNORECASE = i % 2; printf "%d", match("xA", "a") } print """#,
                "0202",
            ),
        ],
    );
}

#[test]
fn sub_and_gsub_replace_matches() {
    check_begin(
        &[],
        &[
            (r#"s = "aaa"; print sub(/a/, "b", s), s"#, "1 baa"),
            (
                r#"s = "banana"; print gsub(/an/, "<&>", s), s"#,
                "2 b<an><an>a",
            ),
            (r#"s = "abc"; print gsub(/z/, "y", s), s"#, "0 abc"),
            (r#"s = "aaa"; print gsub(/^a/, "-", s), s"#, "1 -aa"),
            (r#"s = "a.a"; print gsub("\\.", "b", s), s"#, "1 aba"),
            (r#"s = "a.a"; r = @/a/; print gsub(r, "", s), s"#, "2 ."),
            (r#"s = "a1a"; print gsub(1, 2.5, s), s"#, "1 a2.5a"),
            (r#"s = "a\0b\0"; print gsub(/\0/, "-", s), s"#, "2 a-b-"),
            (r#"s = "aaa"; print gsub((/a/), "b", s), s"#, "0 aaa"),
            (r#"s = "aba"; print gsub(/a/, /b/, s), s"#, "2 0b0"),
        ],
    );
}

#[test]
fn gsub_replaces_empty_matches() {
    check_begin(
        &[],
        &[
            (r#"s = "abc"; print gsub(/x*/, "-", s), s"#, "4 -a-b-c-"),
            (r#"s = "xabxxc"; print gsub(/x*/, "-", s), s"#, "4 -a-b-c-"),
            (r#"s = "abc"; print gsub(/b*/, "X", s), s"#, "3 XaXcX"),
            (r#"s = ""; print gsub(/x*/, "-", s), s"#, "1 -"),
            (r#"s = "abc"; print gsub(//, "-", s), s"#, "4 -a-b-c-"),
            (r#"s = "abc"; print gsub(/$/, "-", s), s"#, "1 abc-"),
            (r#"s = "abab"; print gsub(/b|$/, "-", s), s"#, "2 a-a-"),
            (
                r#"s = "hello world"; print gsub(/\</, "-", s), s"#,
                "2 -hello -world",
            ),
            (
                r#"s = "hello world"; print gsub(/\B/, "-", s), s"#,
                "8 h-e-l-l-o w-o-r-l-d",
            ),
            // BUG(gawk): it misses the match at the end, which gensub(/b|\B/, "-", 3, s) finds.
            (r#"s = "b  "; print gsub(/b|\B/, "-", s), s"#, "3 - - -"),
        ],
    );
}

#[test]
fn sub_replacement_backslashes() {
    for (repl, default, posix) in [
        (r"&&", "aXXb", "aXXb"),
        (r"\&", "a&b", "a&b"),
        (r"\\&", r"a\Xb", r"a\Xb"),
        (r"\\\&", r"a\&b", r"a\&b"),
        (r"\\\\&", r"a\\Xb", r"a\\Xb"),
        (r"\q", r"a\qb", r"a\qb"),
        (r"\\q", r"a\\qb", r"a\qb"),
        (r"\1", r"a\1b", r"a\1b"),
        (r"x\", r"ax\b", r"ax\b"),
        (r"\\", r"a\\b", r"a\b"),
        (r"\\\", r"a\\\b", r"a\\b"),
        (r"\\\\", r"a\\b", r"a\\b"),
        (r"\\\\\q", r"a\\\qb", r"a\\\qb"),
        (r"\\\\\\\", r"a\\\\\b", r"a\\\\b"),
        (r"\\\\\\\\&&", r"a\\\\XXb", r"a\\\\XXb"),
        (r"\\\\1\\\\&", r"a\\1\\Xb", r"a\\1\\Xb"),
    ] {
        let literal = repl.replace('\\', r"\\");
        let body = format!(r#"s = "aXb"; sub(/X/, "{literal}", s); print s"#);
        check_begin(&[], &[(&body, default)]);
        check_begin(&["--posix"], &[(&body, posix)]);
    }
}

#[test]
fn sub_and_gsub_store_into_their_target() {
    check_begin(
        &[],
        &[
            (r#"$0 = "a b c"; print gsub(/ /, ":"), $0, NF"#, "2 a:b:c 1"),
            (
                r#"$0 = "a b c"; print sub(/b/, "x y", $0), $3, NF"#,
                "1 y 4",
            ),
            (r#"$0 = "a"; r = "b"; print sub(/a/, r), $0, r"#, "1 b b"),
            (r#"$0 = "a b"; print sub(/a/, $2), $0"#, "1 b b"),
            (
                r#"OFS = "-"; $0 = "a b c"; print gsub(/z/, "", $2), $0; print gsub(/b/, "b", $2), $0"#,
                "0-a b c\n1-a-b-c",
            ),
            (
                r#"$0 = "a b c"; print sub(/b/, "", $2), $0, NF"#,
                "1 a  c 3",
            ),
            (r#"$0 = "a b c"; print sub(/3/, "1", NF), $0"#, "1 a"),
            (r#"print sub(/^/, "q"), $0, NF"#, "1 q 1"),
            (
                r#"OFS = "-"; $0 = "a b c"; $2 = "x"; OFS = ":"; print gsub(/-/, "+"), $0 "," NF"#,
                "2:a+x+c,1",
            ),
            (
                r#"$0 = "a b c"; NF = 2; print gsub(/$/, "!", $0), $0, $2"#,
                "1 a b! b!",
            ),
            (
                r#"$0 = "a b"; $1 = "b"; i = 0; print gsub(/b/, "c", $i), $0"#,
                "2 c c",
            ),
            (
                r#"a["k"] = "xx"; print gsub(/x/, "y", a["k"]), a["k"]"#,
                "2 yy",
            ),
            (
                r#"a[1][2] = "x"; sub(/x/, "y", a[1][2]); print a[1][2]"#,
                "y",
            ),
            (r#"print sub(/z/, "", a[1]), length(a)"#, "0 1"),
            (
                r#"i = 1; a[1] = a[2] = "x"; sub(/x/, i++, a[i]); print a[1], a[2]"#,
                "x 1",
            ),
            (r#"s = "a"; print sub(/a/, s = "b", s), s"#, "0 b"),
            (r#"s = "a"; print sub(s, "&&", s), s"#, "1 aa"),
            (r#"s = "a"; s = sub(/a/, "b", s); print s"#, "1"),
            (r#"print sub(/a/, "b", "abc")"#, "1"),
        ],
    );
    ucmd()
        .arg(
            r#"function f(p) { sub(/a/, "b", p); return p }
               function g(p) { p = "aa"; p = gsub(/a/, "b", p); return p }
               BEGIN { x = "a"; print f(x), x, g() }"#,
        )
        .succeeds()
        .stdout_only("b a 2\n");
    ucmd()
        .arg("{ n += gsub(/o/, \"0\") } 1; END { print n }")
        .pipe_in("foo\nbar\nboo o\n")
        .succeeds()
        .stdout_only("f00\nbar\nb00 0\n5\n");
    ucmd()
        .arg(r#"{ sub(/1/, "2"); print typeof($0), ($0 < 9) }"#)
        .pipe_in("10\n")
        .succeeds()
        .stdout_only("string 1\n");
}

#[test]
fn sub_and_gsub_create_a_missing_target() {
    for fun in ["sub", "gsub"] {
        for (target, rest, expected) in [
            ("$5", r#"print NF, "[" $0 "]""#, "5 [a b]"),
            ("$5", r#"$1 = $1; print NF, "[" $0 "]""#, "5 [a b   ]"),
            ("$(NF + 2)", "print NF", "4"),
            ("$2", "print NF", "2"),
            ("$5", "$0 = $0; print NF", "2"),
            ("x[3]", "print length(x), (3 in x), NF", "1 1 2"),
        ] {
            ucmd()
                .arg(format!(r#"{{ {fun}(/z/, "", {target}); {rest} }}"#))
                .pipe_in("a b\n")
                .succeeds()
                .stdout_only(format!("{expected}\n"));
        }
    }
}

#[test]
fn sub_only_changes_the_type_of_a_target_it_modifies() {
    check_begin(
        &[],
        &[
            ("x = 5; sub(/z/, \"\", x); print typeof(x)", "number"),
            ("x = 5; sub(/5/, 6, x); print typeof(x), x + 1", "string 7"),
            ("sub(/z/, \"\", x); print typeof(x)", "unassigned"),
            ("sub(/^/, \"\", x); print typeof(x)", "string"),
            (
                "x = @/ab/; sub(/a/, \"q\", x); print typeof(x), x",
                "regexp qb",
            ),
            (
                "x = @/ab/; sub(/z/, \"(\", x); print typeof(x), x",
                "regexp ab",
            ),
        ],
    );
}

#[test]
fn sub_and_gsub_honor_ignorecase() {
    check_begin(
        &[],
        &[
            (
                r#"IGNORECASE = 1; s = "aAa"; print gsub(/a/, "b", s), s"#,
                "3 bbb",
            ),
            (
                r#"IGNORECASE = 1; s = "aAa"; print gsub("A", "b", s), s"#,
                "3 bbb",
            ),
        ],
    );
}

#[test]
fn sub_and_gsub_only_take_a_place_or_a_literal_as_target() {
    for fun in ["sub", "gsub"] {
        for target in [
            "x y",
            "(x)",
            "($1)",
            "((x[1]))",
            "x++",
            "--x",
            // BUG(gawk): it aborts on these two when they run.
            "$1++",
            "$NF--",
            "$1 == \"a\"",
            "x = 1",
            "-x",
            "x ? y : z",
            "length(x)",
            "/a/",
            "@/a/",
            "(\"a\")",
        ] {
            ucmd()
                .arg(format!(
                    r#"BEGIN {{ print "ran"; {fun}(/a/, "b", {target}) }}"#
                ))
                .env("UUTILS_DIAG", "always")
                .fails_with_code(1)
                .no_stdout()
                .stderr_contains(format!("Invalid arguments for `{fun}` call"))
                .stderr_contains("Third parameter is not a changeable object");
        }
        for (target, expected) in [("\"a\"", "1\n"), ("5", "0\n"), ("1.5", "0\n")] {
            ucmd()
                .arg(format!(r#"BEGIN {{ print {fun}(/a/, "b", {target}) }}"#))
                .succeeds()
                .stdout_only(expected);
        }
    }
}

#[test]
fn invalid_sub_calls_fail() {
    let array_as_scalar = "Attempted to use an array as a scalar value!";
    for (body, stderr) in [
        (r#"sub("(", "b")"#, "unbalanced ("),
        (r#"a[1]; sub(/a/, "b", a)"#, array_as_scalar),
        (r#"a[1][1]; sub(a[1], "b")"#, array_as_scalar),
        ("a[1][1]; gsub(/a/, a[1])", array_as_scalar),
        (r#"a[1][1]; sub(a[1], "b", x)"#, array_as_scalar),
        ("a[1][1]; gsub(/a/, a[1], x)", array_as_scalar),
        (r#"a[1][1]; sub(/a/, "b", a[1])"#, array_as_scalar),
        (r#"x = @/a/; gsub(/a/, "(", x)"#, "unbalanced ("),
        (r#"x[1] = @/a/; sub(/a/, "[", x[1])"#, "unbalanced ["),
        (r#"a[1]; print gensub(/a/, "b", "g", a)"#, array_as_scalar),
        (
            r#"a[1][1]; print gensub(a[1], "b", "g", "a")"#,
            array_as_scalar,
        ),
        (
            r#"a[1][1]; print gensub(/a/, a[1], "g", "a")"#,
            array_as_scalar,
        ),
        (
            r#"a[1][1]; print gensub(/a/, "b", a[1], "a")"#,
            array_as_scalar,
        ),
        (
            r#"a[1][1]; print gensub(/a/, "b", "g", a[1])"#,
            array_as_scalar,
        ),
    ] {
        ucmd()
            .arg(format!("BEGIN {{ {body} }}"))
            .fails_with_code(2)
            .no_stdout()
            .stderr_contains(stderr);
    }
}

#[test]
fn gensub_replaces_the_chosen_matches() {
    for (how, expected) in [
        (r#""g""#, "XXX"),
        (r#""Gx""#, "XXX"),
        ("1", "Xaa"),
        ("2", "aXa"),
        ("4", "aaa"),
        ("2.9", "aXa"),
        ("0.5", "Xaa"),
        (r#""2x""#, "aXa"),
        ("1e30", "aaa"),
        (r#""+nan""#, "aaa"),
        (r#""-nan""#, "aaa"),
    ] {
        let body = format!(r#"print gensub(/a/, "X", {how}, "aaa")"#);
        check_begin(&[], &[(&body, expected)]);
    }
    check_begin(
        &[],
        &[
            (r#"print gensub(/x*/, "-", 2, "abc")"#, "a-bc"),
            (r#"print gensub(/x*/, "-", 4, "abc")"#, "abc-"),
            (r#"print gensub(/b*/, "-", 2, "abc")"#, "a-c"),
            (r#"print gensub(/b*/, "-", 3, "abc")"#, "ab-c"),
            (r#"print gensub(/b*/, "-", 4, "abc")"#, "abc-"),
            (r#"$0 = "aa"; print gensub(/a/, "b", "g"), $0"#, "bb aa"),
            (
                r#"$0 = "a b"; $2 = "a"; print gensub(/a/, "b", "g"); print gensub(/z/, "b", "g")"#,
                "b b\na a",
            ),
            (r#"s = "aa"; print gensub("a", "b", "g", s), s"#, "bb aa"),
            (r#"print typeof(gensub(/z/, "b", "g", 12))"#, "string"),
            (r#"print typeof(gensub(/z/, "b", "g", @/a/))"#, "string"),
            (r#"print typeof(gensub(/z/, "b", "g", x))"#, "unassigned"),
            (
                r#"IGNORECASE = 1; print gensub(/A/, "q", "g", "aAa")"#,
                "qqq",
            ),
        ],
    );
}

#[test]
fn gensub_replacement_groups_and_backslashes() {
    check_begin(
        &[],
        &[
            (
                r#"print gensub(/(a)(b)?/, "[\\1|\\2|\\3|\\0|&]", "g", "abac")"#,
                "[a|b||ab|ab][a|||a|a]c",
            ),
            (
                r#"print gensub(/([a-z]+) ([a-z]+)/, "\\2 \\1", "g", "a b, c d")"#,
                "b a, d c",
            ),
            (r#"print gensub(/(b)/, "<\\1>", 2, "abcb")"#, "abc<b>"),
            (r#"print gensub(/(b)/, "<\\1>", "g", "éb")"#, "é<b>"),
            (r#"print gensub(/(b*)/, "<\\1>", 2, "bb")"#, "bb<>"),
            (
                r#"print gensub(/x*(b?)/, "<\\1>", "g", "abc")"#,
                "<>a<b>c<>",
            ),
            (r#"print gensub(/a|(b)/, "<\\1>", "g", "ab")"#, "<><b>"),
            (
                r#"print gensub(/(\<a)/, "[\\1]", "g", "aaa a")"#,
                "[a]aa [a]",
            ),
            (
                r#"print gensub(/(\Ba)/, "[\\1]", "g", "aaa a")"#,
                "a[a][a] a",
            ),
            (
                r#"print gensub(/(\>,[a-z]+)/, "[\\1]", "g", "ab,cd,ef")"#,
                "ab[,cd][,ef]",
            ),
            (r#"print gensub(/(^a)/, "[\\1]", "g", "aaa")"#, "[a]aa"),
            (
                // BUG(gawk): the group holds text from outside the match.
                r#"print gensub(/(a)x((b?c|d)|e)|f/, "[\\1]", 2, "axbc--axbc")"#,
                "axbc--[a]",
            ),
            (r#"print gensub(/(^a|b)/, "[\\1]", "g", "aab")"#, "[a]a[b]"),
            (r#"print gensub(/(a$|b)/, "[\\1]", "g", "aba")"#, "a[b][a]"),
            (
                r#"print gensub(/(b)/, "[\\1]", "g", "a\0b\nb")"#,
                "a\0[b]\n[b]",
            ),
            (
                // BUG(gawk): the group is empty.
                r#"print gensub(/(a)x(((b)|c)|d)|e/, "[\\1]", "g", "axb")"#,
                "[a]",
            ),
            (
                r#"print gensub("x)(a)", "<\\1>", "g", "x)a x)a")"#,
                "<a> <a>",
            ),
            (
                r#"print gensub("[)]()|x)(\\)|a)", "<\\2>", "g", "x)) x)a )x))")"#,
                "<)> <a> <><)>",
            ),
        ],
    );
    for (repl, expected) in [
        (r"\&", "a&b"),
        (r"\\&", r"a\Xb"),
        (r"\\\&", r"a\&b"),
        (r"\q", "aqb"),
        (r"\\q", r"a\qb"),
        (r"\\1", r"a\1b"),
        (r"x\", r"ax\b"),
        (r"\\\", r"a\\b"),
    ] {
        let literal = repl.replace('\\', r"\\");
        let body = format!(r#"print gensub(/X/, "{literal}", "g", "aXb")"#);
        check_begin(&[], &[(&body, expected)]);
    }
}

#[cfg(unix)]
#[test]
fn gensub_groups_in_a_utf8_locale() {
    for (body, expected) in [
        (r#"/(\Ba)/, "[\\1]", "g", "aaéa""#, "a[a]é[a]"),
        (r#"/(\<a)/, "[\\1]", "g", "a aéa""#, "[a] [a]éa"),
        (r#"/(\B.)/, "[\\1]", "g", "aé日 é""#, "a[é][日] é"),
        (r#"/(b|日)/, "<\\1>", "g", "éb日日b""#, "é<b><日><日><b>"),
        (r#"/(x?)/, "<\\1>", "g", "é日x""#, "<>é<>日<x>"),
        (r#"/(x?)/, "<\\1>", 3, "日éa""#, "日é<>a"),
        (r#"/(x|y?)/, "<\\1>", "g", "éyé""#, "<>é<y>é<>"),
        (r#"/(\Bb)/, "<\\1>", "g", "ab\xffbb""#, "a<b>\u{fffd}b<b>"),
        (r#"/(\<b)/, "<\\1>", "g", "b\xffb""#, "<b>\u{fffd}<b>"),
    ] {
        let result = ucmd()
            .env("LC_ALL", "C.UTF-8")
            .arg(format!("BEGIN {{ print gensub({body}) }}"))
            .succeeds();
        assert_eq!(
            String::from_utf8_lossy(result.stdout()),
            format!("{expected}\n"),
            "{body}"
        );
    }
}

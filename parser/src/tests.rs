// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

mod ast_gen;
mod prop_tests;
mod utils;

use bumpalo::Bump;

use crate::{
    FileCache, Parser,
    diagnostics::ParsingError,
    s, test_parser,
    tests::utils::{parse, parse_error_span, spanned_snippet},
};

#[test]
fn test_parser_meta_holy_macro() {
    let source = "
        @load \"lib_foo.1\";
        @load \"lib_bar.so\";

        BEGIN { print 1 + 1 }
        BEGIN { 2 + 2 == 4\nprint \"foo\" }
        { if (a) print 2; }
        $0 == \"lisp would be proud\";
        function foo(a, b) { print a ? b : c }
    ";
    test_parser!(source => {
        loads: ["lib_foo.1", "lib_bar.so"],
        begin: [
            s![(body (Print (Add 1 1)))],
            s![(body (Eq (Add 2 2) 4) (Print "foo"))]
        ],
        rules: [
            s![(body (if awk::a (body (Print 2))))],
            s![(Eq (Record 0) "lisp would be proud")] => None,
        ],
        functions: [
            (
                "awk::foo",
                &["awk::a", "awk::b"],
                s![(body (Print (?: awk::a awk::b awk::c)))]
            )
        ],
    });
}

#[test]
fn test_parser_valid_patterns() {
    let source = "
        BEGIN { print }
        END { print }
        BEGINFILE { print }
        ENDFILE { print }
        $0 == 1 && /x/ { print }
        /abc/ { print }
        !$0, x::a ? b : c { print }
        awk;
        1 + 1 \n { print }
        { print }
        a in arr { print }
    ";
    const BODY: &str = "(body (Print))";
    test_parser!(source => {
        begin: [BODY],
        end: [BODY],
        begin_file: [BODY],
        end_file: [BODY],
        rules: [
            s![(And (Eq (Record 0) 1) /x/)] => BODY,
            s![/abc/] => BODY,
            s![(Range (Negation (Record 0)) (?: x::a awk::b awk::c))] => BODY,
            s![awk::awk] => None,
            s![(Add 1 1)] => None,
            BODY,
            BODY,
            s![(In awk::arr awk::a)] => s![(body (Print))],
        ],
    });
}

#[test]
fn test_parser_invalid_patterns() {
    test_parser!(is_err!("BEGIN", "END", "BEGINFILE", "ENDFILE", "print 1;"));
}

#[test]
fn test_parser_statement_end_after_command() {
    test_parser!("{ print 1; { print 2 } } {;} { print; } { { print }; }" => {
        rules: [
            s![(body (Print 1) (Print 2))],
            s![(body)],
            s![(body (Print))],
            s![(body (Print))],
        ],
    });
    test_parser!(is_err!(
        "{ print 1 { 1 + 1 } }",
        "{ print 1 { } }",
        "{ printf \"%d\" 1 { } }",
        "{ print 1 print 2 }",
        "{ 1 + 1 print 1 }",
        "{ delete x print 1 }",
        "{ 2 + 1 delete x }"
    ));
}

#[test]
fn test_parser_statement_bodies() {
    let source = "
        { if (1); }
        { if (1); else; }
        { if (1) print; }
        { if (1) print; else; }
        { if (1); else print; }
        { for (;;); }
        { while (1); }
    ";
    test_parser!(source => {
        rules: [
            s![(body (if 1 (body)))],
            s![(body (if 1 (body) (else (body))))],
            s![(body (if 1 (body (Print))))],
            s![(body (if 1 (body (Print)) (else (body))))],
            s![(body (if 1 (body) (else (body (Print)))))],
            s![(body (for (pass) (pass) (pass) (body)))],
            s![(body (while 1 (body)))],
        ],
    });
    test_parser!(is_err!(
        "{ if (1) }",
        "{ if (1); else }",
        "{ if (1) }",
        "{ if (1) 1 + 1 else }",
        "{ if (1) print 1 else }",
        "{ if (1) 1 + 1; else }",
        "{ if (1) print 1; else }",
        "{ while (1) }",
        "{ for (;;) }"
    ));
}

#[test]
fn test_parser_reserved_qualified_identifiers() {
    test_parser!(is_err!(
        "{ if::while }",
        "{ foo::while }",
        "{ while::foo }",
        "@namespace \"if\"; BEGIN {}",
        "function foo::while() {}",
        "function while::foo() {}"
    ));
}

#[test]
fn test_parser_non_assoc() {
    test_parser!(is_err!(
        "a == b == c",
        "a != b != c",
        "a > b > c",
        "a < b < c",
        "a >= b >= c",
        "a <= b <= c"
    ));
}

#[test]
fn test_parser_exponentiation() {
    let source = "
        { 2 ^ 1 }
        { 2 ** 1 }
        { 2 ^ 3 ^ 4 }
        { 2 * 3 ^ 4 }
        { 2 ^ 3 * 4 }
    ";
    test_parser!(source => {
        rules: [
            s![(body (Raise 2 1))],
            s![(body (Raise 2 1))],
            s![(body (Raise 2 (Raise 3 4)))],
            s![(body (Multiply 2 (Raise 3 4)))],
            s![(body (Multiply (Raise 2 3) 4))],
        ],
    });
}

#[test]
fn test_parser_multiplicative_precedence() {
    let source = "
        { 2 * 3 % 4 }
        { 2 % 3 * 4 }
    ";
    test_parser!(source => {
        rules: [
            s![(body (Modulo (Multiply 2 3) 4))],
            s![(body (Multiply (Modulo 2 3) 4))],
        ],
    });
}

#[test]
fn test_parser_relaxed_assignments() {
    let source = "
        { 1 + 0 && x = 1 }
        { 1 + 0 || x = 1 }
        { 1 + 0 >= x = 1 }
        { 1 + 0 < x = 1 }
        { 1 + 0 ~ x = 1 }
        { 1 + 0 !~ x = 1 }
        { y = @/a/ ? b : c }
        { 1 + 0 || z = @/a/ ? b : c }
        { 1 + 0 || z = /a/ && b || c }
    ";
    test_parser!(
        source => {
            rules: [
                s![(body (And (Add 1 0) (Assignment awk::x 1)))],
                s![(body (Or (Add 1 0) (Assignment awk::x 1)))],
                s![(body (GtE (Add 1 0) (Assignment awk::x 1)))],
                s![(body (Lt (Add 1 0) (Assignment awk::x 1)))],
                s![(body (Matches (Add 1 0) (Assignment awk::x 1)))],
                s![(body (MatchesNot (Add 1 0) (Assignment awk::x 1)))],
                s![(body (?: (Assignment awk::y @/a/) awk::b awk::c))],
                s![(body (?: (Or (Add 1 0) (Assignment awk::z @/a/)) awk::b awk::c))],
                s![(body (Or (Add 1 0) (Assignment awk::z (Or (And /a/ awk::b) awk::c))))],
            ],
        }
    );
    test_parser!(is_err!("{ 1 + x = 1 }", "{ x y = 1 }", "{ 1 + 2 * x = 1 }"));
}

#[test]
fn test_parser_inc_dec() {
    let source = r#"
        { ++a $0-- }
        { --a[2] ++$(1 + 1) }
        { a++ a["x"]-- }
        { --a $"a"++ }
        { --a/a++ a++/--a }
        { $(a--) $a++ }
        { $--a $(++a) }
    "#;
    test_parser!(source => {
        rules: [
            s![(body (Concat (IncrementL awk::a) (DecrementR (Record 0))))],
            s![(body (Concat (DecrementL (Index awk::a 2)) (IncrementL (Record (Add 1 1)))))],
            s![(body (Concat (IncrementR awk::a) (DecrementR (Index awk::a "x"))))],
            s![(body (Concat (DecrementL awk::a) (IncrementR (Record "a"))))],
            s![(body (Concat (Divide (DecrementL awk::a) (IncrementR awk::a))
                (Divide (IncrementR awk::a) (DecrementL awk::a))))],
            s![(body (Concat (Record (DecrementR awk::a))
                (IncrementR (Record awk::a))))],
            s![(body (Concat (Record (DecrementL awk::a))
                (Record (IncrementL awk::a))))],
        ],
    });
    // these should parse as (Cat (--L (++R $0)) a), or otherwise error out.
    // FIXME: not treated as errors yet.
    // test_parser!(is_err!("{ $0++ --a }", "{ ++$0 ++a }"));
}

#[test]
fn test_parser_nested_field_increments() {
    let source = r"
        { $$1++ }
        { $$1-- }
        { $$$1++ }
        { $$x++ }
        { $$a[1]++ }
        { $$(1)++ }
        { $$1++++ }
        { $$$1++++ }
        { $$0++-- }
        { ++$$1++ }
        { $$1++ = 2 }
    ";
    test_parser!(source => {
        rules: [
            s![(body (Record (IncrementR (Record 1))))],
            s![(body (Record (DecrementR (Record 1))))],
            s![(body (Record (Record (IncrementR (Record 1)))))],
            s![(body (Record (IncrementR (Record awk::x))))],
            s![(body (Record (IncrementR (Record (Index awk::a 1)))))],
            s![(body (Record (IncrementR (Record 1))))],
            s![(body (IncrementR (Record (IncrementR (Record 1)))))],
            s![(body (Record (IncrementR (Record (IncrementR (Record 1))))))],
            s![(body (DecrementR (Record (IncrementR (Record 0)))))],
            s![(body (IncrementL (Record (IncrementR (Record 1)))))],
            s![(body (Assignment (Record (IncrementR (Record 1))) 2))],
        ],
    });
}

#[test]
fn test_parser_single_field_increments() {
    let source = r"
        { $1++ }
        { $x++ }
        { $(1)++ }
        { $i++ + 1 }
        { $x++ * 2 ^ $y-- }
        { $NF-- }
        { ++$$1 }
        { $($1)++ }
        { $(($1))-- }
    ";
    test_parser!(source => {
        rules: [
            s![(body (IncrementR (Record 1)))],
            s![(body (IncrementR (Record awk::x)))],
            s![(body (IncrementR (Record 1)))],
            s![(body (Add (IncrementR (Record awk::i)) 1))],
            s![(body (Multiply (IncrementR (Record awk::x)) (Raise 2 (DecrementR (Record awk::y)))))],
            s![(body (DecrementR (Record NF)))],
            s![(body (IncrementL (Record (Record 1))))],
            s![(body (IncrementR (Record (Record 1))))],
            s![(body (DecrementR (Record (Record 1))))],
        ],
    });
}

#[test]
fn test_parser_arrays() {
    let source = "
        { a[1]; a[1] = x = b[2] = 2 + 2 }
        { ++a[1]; print b[a]-- }
        { a[1, 2, 3, \"a\"] += 1 }
        { print a in arr, (1, 2, \"a\") in arr }
        { print $((1, 2) in a) }
    ";
    test_parser!(source => {
        rules: [
            s![(body (Index awk::a 1)
                (Assignment (Index awk::a 1)
                (Assignment awk::x (Assignment (Index awk::b 2) (Add 2 2)))))],
            s![(body (IncrementL (Index awk::a 1))
                (Print (DecrementR (Index awk::b awk::a))))],
            s![(body (AddAssign (Index awk::a 1 2 3 "a") 1))],
            s![(body (Print (In awk::arr awk::a) (In awk::arr 1 2 "a")))],
            s![(body (Print (Record (In awk::a 1 2))))],
        ],
    });

    test_parser!(
        r#"{
            $1 in a; -1 in a; !x in a; 1 2 in a; 1 + 2 in a; 1 == 2 in a; x ~ y in a
            x && y in a; x in a in b; x = y in a; x in a ? 1 : 2; getline < "f" in a; getline x in a
        }"# => {
            rules: [s![(body
                (In awk::a (Record 1)) (In awk::a (Negative 1)) (In awk::a (Negation awk::x))
                (In awk::a (Concat 1 2)) (In awk::a (Add 1 2)) (In awk::a (Eq 1 2))
                (In awk::a (Matches awk::x awk::y)) (And awk::x (In awk::a awk::y))
                (In awk::b (In awk::a awk::x)) (Assignment awk::x (In awk::a awk::y))
                (?: (In awk::a awk::x) 1 2) (In awk::a (getline< "f")) (In awk::a (getline awk::x))
            )]],
        }
    );

    test_parser!(is_err!(
        "$(1, 2) in arr",
        "x in 2",
        "2[1]",
        "\"a\"[2]",
        "2 in a = 1"
    ));
}

#[test]
fn test_parser_nested_arrays() {
    let source = "
        { a[1][2] }
        { a[1][2][3] }
        { a[1][2] = 2 }
        { a[1][2][3] = 2 }
        { a[1][2][3][4][5] = 2 }
        { ++a[1][2] }
        { a[1][2]-- }
        { a[1][2] += 1 }
        { b = a[1][2] }
        { b = a[1][2][3] }
        { a[1, 2][3] }
        { a[1][2, 3] }
    ";
    test_parser!(source => {
        rules: [
            s![(body (Index (Index awk::a 1) 2))],
            s![(body (Index (Index (Index awk::a 1) 2) 3))],
            s![(body (Assignment (Index (Index awk::a 1) 2) 2))],
            s![(body (Assignment (Index (Index (Index awk::a 1) 2) 3) 2))],
            s![(body (Assignment (Index (Index (Index (Index (Index awk::a 1) 2) 3) 4) 5) 2))],
            s![(body (IncrementL (Index (Index awk::a 1) 2)))],
            s![(body (DecrementR (Index (Index awk::a 1) 2)))],
            s![(body (AddAssign (Index (Index awk::a 1) 2) 1))],
            s![(body (Assignment awk::b (Index (Index awk::a 1) 2)))],
            s![(body (Assignment awk::b (Index (Index (Index awk::a 1) 2) 3)))],
            s![(body (Index (Index awk::a 1 2) 3))],
            s![(body (Index (Index awk::a 1) 2 3))],
        ],
    });

    test_parser!(is_err!(
        "{ 2[1][2] }",
        "{ \"a\"[1][2] }",
        "{ (a + b)[1][2] }"
    ));
}

#[test]
fn test_parser_one_dim_in_followers() {
    test_parser!(is_err!(
        "{ x = e in place + 1 }",
        "{ x = e in place - 1 }",
        "{ x = e in place * 2 }",
        "{ x = e in place \"concat\" }",
        "{ x = e in place y }",
        "{ x = e in place $1 }",
        "{ x = e in place (1) }",
        "{ x = e in place | getline }",
        "{ x = e in place |& getline }",
        "{ print (e) in place + 1 }",
        "{ print (e) in place \"z\" }",
        "{ printf (e) in place + 1 }",
        "{ printf (e) in place \"z\" }",
        "{ print (e) in place * 2 }",
        "{ print (e) in place - 1 }",
        "{ print (e) in place (1) }"
    ));

    test_parser!(r#"
        { x = e in place == 1 }
        { x = e in place ~ 1 }
        { x = e in place && 1 }
        { x = e in place || 1 }
        { x = e in place ? 1 : 2 }
        { x = e in place in place }
        { x = (1, 2) in place + 1 }
        { x = (1, 2) in place "concat" }
        { x = (1, 2) in place | getline }
        { print e in place | "cat" }
        { print (e in place) + 1 }
        { print (e in place) "z" }
        { print (e) in place | "cat" }
        { print (e) in place }
        { print (e) in place, 2 }
    "# => {
        rules: [
            s![(body (Assignment awk::x (Eq (In awk::place awk::e) 1)))],
            s![(body (Assignment awk::x (Matches (In awk::place awk::e) 1)))],
            s![(body (Assignment awk::x (And (In awk::place awk::e) 1)))],
            s![(body (Assignment awk::x (Or (In awk::place awk::e) 1)))],
            s![(body (Assignment awk::x (?: (In awk::place awk::e) 1 2)))],
            s![(body (Assignment awk::x (In awk::place (In awk::place awk::e))))],
            s![(body (Assignment awk::x (Add (In awk::place 1 2) 1)))],
            s![(body (Assignment awk::x (Concat (In awk::place 1 2) "concat")))],
            s![(body (Assignment awk::x (getline| (In awk::place 1 2))))],
            s![(body (Print (In awk::place awk::e) (| "cat")))],
            s![(body (Print (Add (In awk::place awk::e) 1)))],
            s![(body (Print (Concat (In awk::place awk::e) "z")))],
            s![(body (Print (In awk::place awk::e) (| "cat")))],
            s![(body (Print (In awk::place awk::e)))],
            s![(body (Print (In awk::place awk::e) 2))],
        ],
    });
}

#[test]
fn test_parser_for_loop() {
    let source = "
        { for (i = 0; i < n; i++) print }
        { for (; i < n; i++) print }
        { for (i = 0; ; i++) print }
        { for (i = 0; i < n;) print }
        { for (;; i++) print }
        { for (; i < n;) print }
        { for (i = 0; ;) print }
        { for (;;) print }
        { for ((i in arr); a; b) print }
        { for (((i, 2) in arr); ;) print }
        { for (k in array) print }
    ";
    test_parser!(
        source => {
            rules: [
                s![(body (for (Assignment awk::i 0) (Lt awk::i awk::n) (IncrementR awk::i)
                    (body (Print))))],
                s![(body (for (pass) (Lt awk::i awk::n) (IncrementR awk::i)
                    (body (Print))))],
                s![(body (for (Assignment awk::i 0) (pass) (IncrementR awk::i)
                    (body (Print))))],
                s![(body (for (Assignment awk::i 0) (Lt awk::i awk::n) (pass)
                    (body (Print))))],
                s![(body (for (pass) (pass) (IncrementR awk::i) (body (Print))))],
                s![(body (for (pass) (Lt awk::i awk::n) (pass) (body (Print))))],
                s![(body (for (Assignment awk::i 0) (pass) (pass) (body (Print))))],
                s![(body (for (pass) (pass) (pass) (body (Print))))],
                s![(body (for (In awk::arr awk::i) awk::a awk::b (body (Print))))],
                s![(body (for (In awk::arr awk::i 2) (pass) (pass) (body (Print))))],
                s![(body (for-each awk::k awk::array (body (Print))))],
            ],
        }
    );

    test_parser!(is_err!("{ for(x in array; a; b) {} }"));
}

#[test]
fn test_parser_logical_operators() {
    let source = r"
        { a && b && c == 3 }
        { a || b > 2 || c }
        { 1 ~ /a/ || b && c }
        { !a }
        { !(a && b) }
    ";
    test_parser!(source => {
        rules: [
            s![(body (And (And awk::a awk::b) (Eq awk::c 3)))],
            s![(body (Or (Or awk::a (Gt awk::b 2)) awk::c))],
            s![(body (Or (Matches 1 @/a/) (And awk::b awk::c)))],
            s![(body (Negation awk::a))],
            s![(body (Negation (And awk::a awk::b)))],
        ],
    });
}

#[test]
fn test_parser_delete() {
    let source = r"
        { delete arr[k] }
        { delete arr[i, j] }
        { delete arr }
    ";
    test_parser!(source => {
        rules: [
            "(body (delete (Index awk::arr awk::k)))",
            "(body (delete (Index awk::arr awk::i awk::j)))",
            "(body (delete awk::arr))",
        ],
    });
}

#[test]
fn test_parser_if() {
    let source = r"
        { if (a) print }
        { if (k in arr) print; else if (x) print; else print; }
        { if (x == 1 && 2) print 1; else print 0 }
    ";
    test_parser!(source => {
        rules: [
            s![(body (if awk::a (body (Print))))],
            s![(body (if (In awk::arr awk::k) (body (Print)) (else (body (if awk::x
                (body (Print)) (else (body (Print))))))))],
            s![(body (if (And (Eq awk::x 1) 2) (body (Print 1)) (else (body (Print 0)))))],
        ],
    });
}

#[test]
fn test_parser_dangling_else() {
    let source = "{ if (a) if (b) print 1; else print 2 }";
    test_parser!(source => {
        rules: [s![(body (if awk::a (body (if awk::b (body (Print 1)) (else (body (Print 2)))))))]],
    });
}

#[test]
fn test_parser_while() {
    let source = r"
        { while (a < 10) a++ }
        { while (1) { print a; if (a > 5) break } }
    ";
    test_parser!(source => {
        rules: [
            s![(body (while (Lt awk::a 10) (body (IncrementR awk::a))))],
                s![(body (while 1 (body (Print awk::a) (if (Gt awk::a 5) (body (break))))))]
        ],
    });
}

#[test]
fn test_parser_do_while() {
    let source = r"
        { do { a++ } while (a < 10) }
        { do { print; break } while (a--) }
    ";
    test_parser!(source => {
        rules: [
            s![(body (do-while (body (IncrementR awk::a)) (Lt awk::a 10)))],
            s![(body (do-while (body (Print) (break)) (DecrementR awk::a)))],
        ],
    });
}

#[test]
fn test_parser_pratt_error_spans() {
    let source = "{ 1 = x }";
    let span = parse_error_span(source);
    assert!(matches![
        parse(source, &Bump::new()),
        Err(ParsingError::OperatorExpectsVariable(_))
    ]);
    assert_eq!(spanned_snippet(source, span), "1 =");

    let source = "{ ++1 }";
    let span = parse_error_span(source);
    assert_eq!(spanned_snippet(source, span), "++1");

    let source = "{ 1[2] }";
    let span = parse_error_span(source);
    assert_eq!(spanned_snippet(source, span), "1[");

    let source = "{ 1 + 2 = x }";
    let span = parse_error_span(source);
    assert_eq!(spanned_snippet(source, span), "1 + 2 =");

    let source = "{ x in 2 }";
    let span = parse_error_span(source);
    assert_eq!(spanned_snippet(source, span), "2");

    // Non-associative operators keep the offending token's span.
    let source = "{ a == b == c }";
    let span = parse_error_span(source);
    assert!(matches![
        parse(source, &Bump::new()),
        Err(ParsingError::NonAssociativeOperator(_))
    ]);
    assert_eq!(spanned_snippet(source, span), "==");

    let source = "{ (1 + 2 }";
    let span = parse_error_span(source);
    assert!(matches![
        parse(source, &Bump::new()),
        Err(ParsingError::UnclosedParenthesisExpression(_))
    ]);
    assert_eq!(spanned_snippet(source, span), "(1 + 2 }");

    let source = "{ a[1 }";
    let span = parse_error_span(source);
    assert!(matches![
        parse(source, &Bump::new()),
        Err(ParsingError::UnclosedArrayAccess(_))
    ]);
    assert_eq!(spanned_snippet(source, span), "a[1 }");
}

#[test]
fn test_parser_switch() {
    let source = r#"
        { switch (x) { case 1: print; case "a": print 2; default: print 3 } }
        { switch (1 + 1) { case /pat/: print } }
    "#;
    test_parser!(source => {
        rules: [
                s![(body (switch awk::x
                    (case 1 (body (Print)))
                    (case "a" (body (Print 2)))
                    (default 2 (body (Print 3)))))],
            s![(body (switch (Add 1 1) (case /pat/ (body (Print)))))],
        ],
    });

    test_parser!(is_err!(
        "{ switch (x) { default: print; default: print } }",
        "{ switch (x) { case a: print } }"
    ));
}

#[test]
fn test_parser_getline() {
    let source = r#"
        { getline }
        { getline x }
        { getline < "f" }
        { getline x < "f" }
        { "cmd" | getline }
        { "cmd" | getline x }
        { "cmd" |& getline }
        { "cmd" |& getline x }
    "#;
    test_parser!(source => {
        rules: [
            s![(body (getline))],
            s![(body (getline awk::x))],
            s![(body (getline< "f"))],
            s![(body (getline< "f" awk::x))],
            s![(body (getline| "cmd"))],
            s![(body (getline| "cmd" awk::x))],
            s![(body (getline|& "cmd"))],
            s![(body (getline|& "cmd" awk::x))],
        ],
    });
}

#[test]
fn test_parser_getline_operand_precedence() {
    let source = r#"
        { getline < "f" "g" }
        { getline < "f" + 1 }
        { getline < "f" ++x }
        { getline < "f" | getline }
        { getline x + 1 }
        { getline x "g" }
        { getline $x ^ 2 }
        { "cmd" | getline x + 1 }
    "#;
    test_parser!(source => {
        rules: [
            s![(body (Concat (getline< "f") "g"))],
            s![(body (getline< (Add "f" 1)))],
            s![(body (Concat (getline< "f") (IncrementL awk::x)))],
            s![(body (getline| (getline< "f")))],
            s![(body (Add (getline awk::x) 1))],
            s![(body (Concat (getline awk::x) "g"))],
            s![(body (Raise (getline (Record awk::x)) 2))],
            s![(body (Add (getline| "cmd" awk::x) 1))],
        ],
    });
}

#[test]
fn test_parser_getline_field_increments() {
    let source = r#"
        { getline $x++ }
        { getline $1-- < "f" }
        { "cmd" | getline $(x)++ }
        { "cmd" |& getline $a[1]-- }
        { getline $1 ++x }
        { getline $1 --x }
        { getline $1++ ++x }
        { (getline $1) ++x }
        { getline x ++y }
        { getline a[1] ++y }
        { getline $$1++ }
        { "cmd" | getline $$1-- }
        { getline $$1++++ }
    "#;
    test_parser!(source => {
        rules: [
            s![(body (getline (IncrementR (Record awk::x))))],
            s![(body (getline< "f" (DecrementR (Record 1))))],
            s![(body (getline| "cmd" (IncrementR (Record awk::x))))],
            s![(body (getline|& "cmd" (DecrementR (Record (Index awk::a 1)))))],
            s![(body (Concat (getline (IncrementR (Record 1))) awk::x))],
            s![(body (Concat (getline (DecrementR (Record 1))) awk::x))],
            s![(body (Concat (getline (IncrementR (Record 1))) (IncrementL awk::x)))],
            s![(body (Concat (getline (Record 1)) (IncrementL awk::x)))],
            s![(body (Concat (getline awk::x) (IncrementL awk::y)))],
            s![(body (Concat (getline (Index awk::a 1)) (IncrementL awk::y)))],
            s![(body (getline (Record (IncrementR (Record 1)))))],
            s![(body (getline| "cmd" (Record (DecrementR (Record 1)))))],
            s![(body (getline (IncrementR (Record (IncrementR (Record 1))))))],
        ],
    });

    for source in [
        "{ getline x++ }",
        "{ getline a[1]-- }",
        "{ getline $x++++ }",
        r#"{ "cmd" | getline x++ }"#,
    ] {
        assert!(parse(source, &Bump::new()).is_err(), "{source}");
    }
}

#[test]
fn test_parser_printf() {
    let source = r#"
        { printf "%d", 1, 2 }
        { printf("%d", 1) }
    "#;
    test_parser!(source => {
        rules: [
            s![(body (Printf "%d" 1 2))],
            s![(body (Printf "%d" 1))],
        ],
    });
}

#[test]
fn test_parser_print_list_after_parenthesized_first_expression() {
    let source = r#"
        { print ($1) "-", $2 }
        { print (1) + 1, 2, 3 }
        { print (1) ? "a" : "b", 2 }
    "#;
    test_parser!(source => {
        rules: [
            s![(body (Print (Concat (Record 1) "-") (Record 2)))],
            s![(body (Print (Add 1 1) 2 3))],
            s![(body (Print (?: 1 "a" "b") 2))],
        ],
    });
}

#[test]
fn test_parser_control_flow() {
    let source = r"
        { next }
        { nextfile }
        { exit }
        { exit 1 }
        { while (0) { break; continue } }
        { for (;;) { break; continue } }
        { do { break; continue } while (0) }
        { for (k in a) { break; continue } }
        { switch (x) { case 1: break } }
        function f() { return 1 }
    ";
    test_parser!(source => {
        rules: [
            s![(body (next))],
            s![(body (nextfile))],
            s![(body (exit))],
            s![(body (exit 1))],
            s![(body (while 0 (body (break) (continue))))],
            s![(body (for (pass) (pass) (pass) (body (break) (continue))))],
            s![(body (do-while (body (break) (continue)) 0))],
            s![(body (for-each awk::k awk::a (body (break) (continue))))],
            s![(body (switch awk::x (case 1 (body (break)))))],
        ],
        functions: [
            ("awk::f", &[], "(body (return 1))"),
        ],
    });

    test_parser!(is_err!(
        "{ break }",
        "{ continue }",
        "{ return }",
        "{ return 1 }",
        "{ if (1) break }",
        "{ if (1) continue }",
        "{ if (1) return }",
        "{ switch (x) { case 1: continue } }",
        "{ switch (x) { case 1: return } }"
    ));

    let arena = Bump::new();
    assert!(matches![
        parse("{ break }", &arena),
        Err(ParsingError::BreakOutsideLoopOrSwitch(_))
    ]);
    assert!(matches![
        parse("{ continue }", &arena),
        Err(ParsingError::ContinueOutsideLoop(_))
    ]);
    assert!(matches![
        parse("{ return }", &arena),
        Err(ParsingError::ReturnOutsideFunction(_))
    ]);
    assert!(matches![
        parse("{ switch (x) { case 1: continue } }", &arena),
        Err(ParsingError::ContinueOutsideLoop(_))
    ]);
    assert!(parse("function f() { return }", &arena).is_ok());
}

#[test]
fn test_parser_redirection() {
    let source = r#"
        { print > "out" }
        { print >> "out" }
        { print | "cmd" }
        { print |& "cmd" }
        { print (1 + 1)/2 > "cmd" }
        { print (1, 2 > 3) }
        { print (1 > 3, 2) > "cmd" }
        { print 1, 2 | "cmd" }
        { print 1 |& "cmd" }
        { print 1 >> ("cmd" > "foo") }
    "#;
    test_parser!(source => {
        rules: [
            s![(body (Print (> "out")))],
            s![(body (Print (>> "out")))],
            s![(body (Print (| "cmd")))],
            s![(body (Print (|& "cmd")))],
            s![(body (Print (Divide (Add 1 1) 2) (> "cmd")))],
            s![(body (Print 1 (Gt 2 3)))],
            s![(body (Print (Gt 1 3) 2 (> "cmd")))],
            s![(body (Print 1 2 (| "cmd")))],
            s![(body (Print 1 (|& "cmd")))],
            s![(body (Print 1 (>> (Gt "cmd" "foo"))))],
        ],
    });
}

#[test]
fn test_parser_regex_matching() {
    let source = r"
        { a ~ /b/ }
        { a !~ /b/ }
        { /x/ ~ /y/ }
    ";
    test_parser!(source => {
        rules: [
            s![(body (Matches awk::a @/b/))],
            s![(body (MatchesNot awk::a @/b/))],
            s![(body (Matches /x/ @/y/))],
        ],
    });
}

#[test]
fn test_parser_sub_targets() {
    let source = r#"
        { sub(/a/, "b", x) }
        { gsub(/a/, "b", $1) }
        { gsub(/a/, y) }
        { gensub(/a/, "b", x) }
        { gensub(/a/, "b", "g", x) }
    "#;
    test_parser!(source => {
        rules: [
            s![(body (Sub /a/ "b", awk::x))],
            s![(body (Gsub /a/ "b", (Record 1)))],
            s![(body (Gsub /a/ awk::y))],
            s![(body (Gensub /a/ "b" awk::x))],
            s![(body (Gensub /a/ "b" "g" awk::x))],
        ],
    });
}

#[test]
fn test_parser_builtin_argument_counts() {
    for (name, accepted) in [
        ("length", 0..=1),
        ("substr", 2..=3),
        ("split", 2..=4),
        ("sub", 2..=3),
        ("gsub", 2..=3),
        ("match", 2..=3),
        ("index", 2..=2),
        ("toupper", 1..=1),
        ("tolower", 1..=1),
        ("gensub", 3..=4),
        ("patsplit", 2..=4),
        ("strtonum", 1..=1),
        ("close", 1..=2),
        ("fflush", 0..=1),
        ("system", 1..=1),
        ("int", 1..=1),
        ("sqrt", 1..=1),
        ("exp", 1..=1),
        ("log", 1..=1),
        ("sin", 1..=1),
        ("cos", 1..=1),
        ("atan2", 2..=2),
        ("rand", 0..=0),
        ("srand", 0..=1),
        ("systime", 0..=0),
        ("mktime", 1..=2),
        ("strftime", 0..=3),
        ("typeof", 1..=2),
        ("isarray", 1..=1),
        ("asort", 1..=3),
        ("asorti", 1..=3),
        ("compl", 1..=1),
        ("lshift", 2..=2),
        ("rshift", 2..=2),
        // gawk only checks these at runtime.
        ("sprintf", 0..=6),
        ("and", 0..=6),
        ("or", 0..=6),
        ("xor", 0..=6),
        // Not in gawk.
        ("join", 1..=1),
        ("yield", 0..=0),
    ] {
        for given in 0..=6 {
            let call = format!("{name}({})", vec!["x"; given].join(", "));
            let source = format!("{{ {call} }}");
            let arena = Bump::new();
            let result = parse(&source, &arena);
            if accepted.contains(&given) {
                assert!(result.is_ok(), "{call}");
            } else {
                assert!(
                    matches!(result, Err(ParsingError::InvalidArgumentCount(_, n, _)) if n == given),
                    "{call}"
                );
                drop(result);
                assert_eq!(spanned_snippet(&source, parse_error_span(&source)), call);
            }
        }
    }
}

#[test]
fn test_parser_unchangeable_target_span() {
    for fun in ["sub", "gsub"] {
        for target in ["x y", "i + 1", "length(x)", "-x"] {
            let source = format!("{{ {fun}(/a/, \"b\", {target}) }}");
            let arena = Bump::new();
            let Err(ParsingError::UnchangeableTarget(_, _, Some(span))) = parse(&source, &arena)
            else {
                panic!("{source}");
            };
            assert_eq!(spanned_snippet(&source, span.into()), target);
        }
    }
}

#[test]
fn test_parser_function_calls() {
    let source = r#"
        { foo(1, 2) }
        { @bar(3) }
        { foo::baz(a, b + 1) }
        { length("foo") }
        { length ("foo") }
        { foo (1) }
    "#;
    test_parser!(source => {
        rules: [
            s![(body (awk::foo 1 2))],
            s![(body (@awk::bar 3))],
            s![(body (foo::baz awk::a (Add awk::b 1)))],
            s![(body (Length "foo"))],
            s![(body (Length "foo"))],
            s![(body (Concat awk::foo 1))],
        ],
    });
    test_parser!(is_err!("foo ()", "foo (1, 2)"));
}

#[test]
fn test_parser_compound_assignments() {
    let source = r"
        { a -= 1 }
        { a *= 2 }
        { a /= 3 }
        { a ^= 4 }
        { a %= 5 }
        { a /= /pat/ }
    ";
    test_parser!(source => {
        rules: [
            s![(body (SubAssign awk::a 1))],
            s![(body (MulAssign awk::a 2))],
            s![(body (DivAssign awk::a 3))],
            s![(body (PowAssign awk::a 4))],
            s![(body (ModAssign awk::a 5))],
            s![(body (DivAssign awk::a /pat/))],
        ],
    });
}

#[test]
fn test_parser_builtin_variables() {
    let source = r"
        { NR; NF; FS; RS; OFS; ORS; FILENAME; ARGC; ARGV; SUBSEP; FNR; OFMT; RSTART; RLENGTH }
    ";
    test_parser!(source => {
        rules: [
            s![(body NR NF FS RS OFS ORS FILENAME ARGC ARGV SUBSEP FNR OFMT RSTART RLENGTH)]
        ],
    });
}

#[test]
fn test_parser_concurrent() {
    let source = r"
        { @concurrent foo(1) }
        function foo(x) {}
    ";
    test_parser!(source => {
        rules: [
            s![(body (@concurrent awk::foo 1))],
        ],
        functions: [("awk::foo", &["awk::x"], s![(body)])],
    });
}

#[test]
fn test_parser_namespace_directive() {
    let source = r#"
        @namespace "my_ns";
        function bar() { print }
    "#;
    test_parser!(source => {
        functions: [("my_ns::bar", &[], "(body (Print))")],
    });
}

#[test]
fn test_parser_unary_and_divide() {
    let source = r"
        { -a; +a; !a; a / b; a + b - c }
        { int(a) }
    ";
    test_parser!(source => {
        rules: [
            s![(body (Negative awk::a) (ToInt awk::a) (Negation awk::a)
                (Divide awk::a awk::b) (Subtract (Add awk::a awk::b) awk::c))],
            s![(body (Int awk::a))],
        ],
    });
}

#[test]
fn test_parser_builtin_in_expression_context() {
    let source = r#"
        BEGIN { print int(3.7); x = length("ab") }
    "#;
    test_parser!(source => {
        begin: [
            r#"(body (Print (Int 3.7)) (Assignment awk::x (Length "ab")))"#
        ],
    });
}

#[test]
fn test_parser_proper_assignments() {
    let source = r"
        { a = 1 }
        { $a = 1 }
        { a[2] = 1 }
        { a[2, 1] = 1 }
        { a[2][1] = 1 }
    ";
    test_parser!(source => {
        rules: [
            s![(body (Assignment awk::a 1))],
            s![(body (Assignment (Record awk::a) 1))],
            s![(body (Assignment (Index awk::a 2) 1))],
            s![(body (Assignment (Index awk::a 2 1) 1))],
            s![(body (Assignment (Index (Index awk::a 2) 1) 1))],
        ],
    });
    test_parser!(is_err!(
        "{ (a) = 1 }",
        "{ ($a) = 1 }",
        "{ (a[2]) = 1 }",
        "{ (a)[2] = 1 }",
        "{ (a[2, 1]) = 1 }",
        "{ (a[2][1]) = 1 }"
    ));
}

#[test]
fn test_rejections_next() {
    test_parser!("{ next }" => {
        rules: [s![(body (next))]],
    });
    test_parser!("BEGIN {} END {} { next }" => {
        begin: ["(body)"],
        end: ["(body)"],
        rules: [s![(body (next))]],
    });
    for e in ["BEGIN", "END", "BEGINFILE", "ENDFILE"] {
        test_parser!(is_err!(&format!("{{}} {e} {{ next }}")));
    }
}

#[test]
fn test_rejections_nextfile() {
    test_parser!("{ nextfile }" => {
        rules: [s![(body (nextfile))]],
    });
    test_parser!("BEGIN {} END {} { nextfile } BEGINFILE { nextfile }" => {
        begin: ["(body)"],
        end: ["(body)"],
        begin_file: ["(body (nextfile))"],
        rules: [s![(body (nextfile))]],
    });
    for e in ["BEGIN", "END", "ENDFILE"] {
        test_parser!(is_err!(&format!("{{}} {e} {{ nextfile }}")));
    }
}

#[test]
fn test_pretty_print_omits_default_namespace() {
    use std::fmt::Write;

    let arena = Bump::new();
    let parser = arena.alloc(Parser::new(&arena, true));
    let source = "{ print a + b }";
    let ast = parser.parse(FileCache::Cli(0), source.as_bytes()).unwrap();
    let mut printed = String::new();
    write!(printed, "{ast}").unwrap();
    assert!(
        !printed.contains("awk::"),
        "pretty-print should omit the default awk namespace: {printed}"
    );
    assert!(printed.contains("print a"));
}

#[test]
fn test_pretty_print_namespace_directive() {
    use std::fmt::Write;

    let arena = Bump::new();
    let parser = arena.alloc(Parser::new(&arena, true));
    let source = r#"
        @namespace "my_ns";
        function bar(x) { print x }
    "#;
    let ast = parser.parse(FileCache::Cli(0), source.as_bytes()).unwrap();
    let mut printed = String::new();
    write!(printed, "{ast}").unwrap();
    assert!(
        printed.contains("@namespace \"my_ns\""),
        "pretty-print should restore @namespace directive: {printed}"
    );
    assert!(
        !printed.contains("my_ns::"),
        "pretty-print should use unqualified names under @namespace: {printed}"
    );
}

#[test]
fn test_pretty_print_namespace_roundtrip() {
    use std::fmt::Write;

    let arena = Bump::new();
    let parser = arena.alloc(Parser::new(&arena, true));
    let source = r#"
        @namespace "my_ns";
        function bar() { x = 1 }
        { print y }
    "#;
    let ast = parser.parse(FileCache::Cli(0), source.as_bytes()).unwrap();
    let mut printed = String::new();
    write!(printed, "{ast}").unwrap();

    let arena2 = Bump::new();
    let parser2 = arena2.alloc(Parser::new(&arena2, true));
    let reparsed = parser2
        .parse(FileCache::Cli(0), printed.as_bytes())
        .unwrap();
    assert_eq!(ast.functions.len(), reparsed.functions.len());
    assert_eq!(ast.rules.len(), reparsed.rules.len());
}

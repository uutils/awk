// This file is part of the uutils awk package.
//
// For the full copyright and license information, please view the LICENSE
// files that was distributed with this source code.

fn main() {
    divan::main();
}

#[cfg(unix)]
mod benches {
    use std::{
        ffi::OsString,
        fmt::Write as _,
        fs::{self, File},
        io::{Write, pipe},
        path::PathBuf,
        thread,
        time::Duration,
    };

    use divan::{Bencher, black_box};
    use uu_awk::uumain;
    use uucore::benchmark::{get_bench_args, setup_test_file};

    fn with_null_stdout(f: impl FnOnce()) {
        let devnull = File::options().write(true).open("/dev/null").unwrap();
        let stdout_bak = rustix::io::dup(rustix::stdio::stdout()).unwrap();
        rustix::stdio::dup2_stdout(&devnull).unwrap();
        f();
        rustix::stdio::dup2_stdout(&stdout_bak).unwrap();
    }

    fn bench_awk(bencher: Bencher, args: Vec<OsString>) {
        with_null_stdout(|| {
            bencher
                .with_inputs(|| args.clone().into_iter())
                .bench_local_values(|args| black_box(uumain(args)));
        });
    }

    #[divan::bench(args = [1_000_000])]
    fn default_rs(bencher: Bencher, num_lines: usize) {
        let file = setup_test_file(&b"alpha beta gamma delta 12345\n".repeat(num_lines));
        bench_awk(
            bencher,
            get_bench_args(&[&"{ n++ } END { print n }", &file]),
        );
    }

    #[divan::bench(args = [1_000_000])]
    fn field_splitting(bencher: Bencher, num_lines: usize) {
        let file = setup_test_file(&b"alpha beta gamma delta 12345\n".repeat(num_lines));
        bench_awk(bencher, get_bench_args(&[&"{ print $1, $5 }", &file]));
    }

    #[divan::bench(args = [200_000])]
    fn record_without_fields(bencher: Bencher, num_lines: usize) {
        let mut line = b"field ".repeat(20);
        line.push(b'\n');
        let file = setup_test_file(&line.repeat(num_lines));
        bench_awk(
            bencher,
            get_bench_args(&[&"{ n += length($0) } END { print n }", &file]),
        );
    }

    #[divan::bench(args = [300_000])]
    fn paragraph_mode(bencher: Bencher, num_paragraphs: usize) {
        let file = setup_test_file(&b"line one\nline two\nline three\n\n".repeat(num_paragraphs));
        bench_awk(
            bencher,
            get_bench_args(&[&"-v", &"RS=", &"{ n++ } END { print n }", &file]),
        );
    }

    #[divan::bench(args = [50_000])]
    fn regex_rs(bencher: Bencher, num_lines: usize) {
        let file = setup_test_file(&b"a123b456c789d012e345f678g901h234\n".repeat(num_lines));
        bench_awk(
            bencher,
            get_bench_args(&[&"-v", &"RS=[0-9]+", &"{ n++ } END { print n }", &file]),
        );
    }

    #[divan::bench(args = [100_000])]
    fn oversized_records(bencher: Bencher, record_len: usize) {
        let mut record = vec![b'x'; record_len];
        record.push(b'\n');
        let file = setup_test_file(&record.repeat(500));
        bench_awk(
            bencher,
            get_bench_args(&[&"{ n += length($0) } END { print n }", &file]),
        );
    }

    #[divan::bench(args = [1_000])]
    fn many_small_files(bencher: Bencher, num_files: usize) {
        let dir = tempfile::tempdir().unwrap();
        let mut args = get_bench_args(&[&"{ n++ } END { print n }"]);
        for i in 1..=num_files {
            let path = dir.path().join(format!("f{i}.txt"));
            fs::write(&path, format!("hello {i}\n")).unwrap();
            args.push(path.into());
        }
        bench_awk(bencher, args);
    }

    #[divan::bench(args = [40], sample_count = 5, sample_size = 1)]
    fn concurrent_paced_pipe(bencher: Bencher, num_lines: usize) {
        let args = get_bench_args(&[
            &"function work(x, i, s) { for (i=0; i<200000; i++) s+=i; return s } \
              { @concurrent work($0) }",
        ]);
        let stdin_bak = rustix::io::dup(rustix::stdio::stdin()).unwrap();

        with_null_stdout(|| {
            bencher
                .with_inputs(|| args.clone().into_iter())
                .bench_local_values(|args| {
                    let (reader, mut writer) = pipe().unwrap();
                    rustix::stdio::dup2_stdin(&reader).unwrap();
                    let producer = thread::spawn(move || {
                        for i in 0..num_lines {
                            writeln!(writer, "{i}").unwrap();
                            thread::sleep(Duration::from_millis(20));
                        }
                    });
                    let code = black_box(uumain(args));
                    producer.join().unwrap();
                    code
                });
        });

        rustix::stdio::dup2_stdin(&stdin_bak).unwrap();
    }

    #[divan::bench(args = [50_000])]
    fn concurrent_hot_file(bencher: Bencher, num_lines: usize) {
        let file = setup_test_file(&b"alpha beta gamma delta 12345\n".repeat(num_lines));
        bench_awk(
            bencher,
            get_bench_args(&[&"function w(x) { print x } { @concurrent w($1) }", &file]),
        );
    }

    fn records(num_lines: usize, separator: char) -> PathBuf {
        let mut data = String::new();
        for i in 0..num_lines {
            let key = i * 7919 % 1009;
            let fields = [
                format!("{i:07}"),
                format!("user{key:04}"),
                ["GET", "POST", "PUT"][i % 3].to_string(),
                format!("/path/{key}/index.html"),
                format!("{}.{:02}", i % 5000, i % 100),
            ];
            data.push_str(&fields.join(&separator.to_string()));
            data.push('\n');
        }
        setup_test_file(data.as_bytes())
    }

    #[divan::bench]
    fn startup(bencher: Bencher) {
        bench_awk(bencher, get_bench_args(&[&"BEGIN { }"]));
    }

    #[divan::bench(args = [2_000])]
    fn compile_large_program(bencher: Bencher, num_functions: usize) {
        let mut program = String::new();
        for i in 0..num_functions {
            writeln!(
                program,
                "function f{i}(a, b) {{ if (a > {i}) b[a] = $1 \" \" a * {i}; return a ~ /x{i}/ }}"
            )
            .unwrap();
        }
        program.push_str("BEGIN { }\n");
        let file = setup_test_file(program.as_bytes());
        bench_awk(bencher, get_bench_args(&[&"-f", &file]));
    }

    #[divan::bench(args = [200_000])]
    fn stdin_records(bencher: Bencher, num_lines: usize) {
        let file = records(num_lines, ' ');
        let args = get_bench_args(&[&"{ n++ } END { print n }"]);
        let stdin_bak = rustix::io::dup(rustix::stdio::stdin()).unwrap();

        with_null_stdout(|| {
            bencher
                .with_inputs(|| {
                    rustix::stdio::dup2_stdin(File::open(&file).unwrap()).unwrap();
                    args.clone().into_iter()
                })
                .bench_local_values(|args| black_box(uumain(args)));
        });

        rustix::stdio::dup2_stdin(&stdin_bak).unwrap();
    }

    #[divan::bench(args = [200_000])]
    fn single_char_rs(bencher: Bencher, num_records: usize) {
        let file = setup_test_file(&b"alpha beta gamma;".repeat(num_records));
        bench_awk(
            bencher,
            get_bench_args(&[&"-v", &"RS=;", &"{ n++ } END { print n }", &file]),
        );
    }

    #[divan::bench(args = [100_000])]
    fn single_char_fs(bencher: Bencher, num_lines: usize) {
        let file = records(num_lines, ',');
        bench_awk(
            bencher,
            get_bench_args(&[&"-F,", &"{ print $2, $5 }", &file]),
        );
    }

    #[divan::bench(args = [10_000])]
    fn regex_fs(bencher: Bencher, num_lines: usize) {
        let file = records(num_lines, ' ');
        bench_awk(
            bencher,
            get_bench_args(&[&"-F", &"[ /.]+", &"{ print $2, $5 }", &file]),
        );
    }

    #[divan::bench(args = [100_000])]
    fn fieldwidths(bencher: Bencher, num_lines: usize) {
        let file = records(num_lines, ' ');
        bench_awk(
            bencher,
            get_bench_args(&[&"-v", &"FIELDWIDTHS=7 1:8 1:3", &"{ print $2, $3 }", &file]),
        );
    }

    #[divan::bench(args = [5_000])]
    fn fpat(bencher: Bencher, num_lines: usize) {
        let file = records(num_lines, ' ');
        bench_awk(
            bencher,
            get_bench_args(&[&"-v", &"FPAT=[a-zA-Z0-9]+", &"{ print $2, NF }", &file]),
        );
    }

    #[divan::bench(args = [200_000])]
    fn print_record(bencher: Bencher, num_lines: usize) {
        let file = records(num_lines, ' ');
        bench_awk(bencher, get_bench_args(&[&"{ print }", &file]));
    }

    #[divan::bench(args = [100_000])]
    fn field_assignment(bencher: Bencher, num_lines: usize) {
        let file = records(num_lines, ' ');
        bench_awk(
            bencher,
            get_bench_args(&[&"-v", &"OFS=,", &"{ $3 = \"x\"; print }", &file]),
        );
    }

    #[divan::bench(args = [20_000])]
    fn printf_formatting(bencher: Bencher, num_lines: usize) {
        let file = records(num_lines, ' ');
        bench_awk(
            bencher,
            get_bench_args(&[&"{ printf \"%-10s|%08d|%.3f\\n\", $2, $1, $5 }", &file]),
        );
    }

    #[divan::bench(args = [50_000])]
    fn regex_pattern(bencher: Bencher, num_lines: usize) {
        let file = records(num_lines, ' ');
        bench_awk(
            bencher,
            get_bench_args(&[&"/user0[0-9]+ (GET|PUT)/ { n++ } END { print n }", &file]),
        );
    }

    #[divan::bench(args = [50_000])]
    fn dynamic_regex(bencher: Bencher, num_lines: usize) {
        let file = records(num_lines, ' ');
        bench_awk(
            bencher,
            get_bench_args(&[
                &"-v",
                &"re=^/path/[0-9]*7/",
                &"$4 ~ re { n++ } END { print n }",
                &file,
            ]),
        );
    }

    #[divan::bench(args = [50_000])]
    fn range_pattern(bencher: Bencher, num_lines: usize) {
        let file = records(num_lines, ' ');
        bench_awk(
            bencher,
            get_bench_args(&[&"/user0001/, /user0002/ { n++ } END { print n }", &file]),
        );
    }

    #[divan::bench(args = [50_000])]
    fn sum_column(bencher: Bencher, num_lines: usize) {
        let file = records(num_lines, ' ');
        bench_awk(
            bencher,
            get_bench_args(&[&"$5 > 100 { s += $5 } END { print s }", &file]),
        );
    }

    #[divan::bench(args = [50_000])]
    fn group_by(bencher: Bencher, num_lines: usize) {
        let file = records(num_lines, ' ');
        bench_awk(
            bencher,
            get_bench_args(&[
                &"{ c[$2]++; s[$2] += $5 } END { for (k in c) print k, c[k], s[k] }",
                &file,
            ]),
        );
    }

    #[divan::bench(args = [20_000])]
    fn deduplicate(bencher: Bencher, num_lines: usize) {
        let file = records(num_lines, ' ');
        bench_awk(bencher, get_bench_args(&[&"!seen[$0]++", &file]));
    }

    #[divan::bench(args = [20_000])]
    fn array_insert_delete(bencher: Bencher, num_keys: usize) {
        let program = format!(
            "BEGIN {{ for (i = 0; i < {num_keys}; i++) a[i] = i; \
             for (i = 0; i < {num_keys}; i += 2) delete a[i]; \
             for (i = 0; i < {num_keys}; i++) n += i in a; print n, length(a) }}"
        );
        bench_awk(bencher, get_bench_args(&[&program]));
    }

    #[divan::bench(args = [100])]
    fn nested_arrays(bencher: Bencher, side: usize) {
        let program = format!(
            "BEGIN {{ for (i = 0; i < {side}; i++) for (j = 0; j < {side}; j++) a[i][j] = i * j; \
             for (i in a) for (j in a[i]) s += a[i][j]; print s }}"
        );
        bench_awk(bencher, get_bench_args(&[&program]));
    }

    #[divan::bench(args = [100_000])]
    fn arithmetic_loop(bencher: Bencher, iterations: usize) {
        let program = format!(
            "BEGIN {{ for (i = 1; i <= {iterations}; i++) s += i % 7 * 2 - i / 3; print s }}"
        );
        bench_awk(bencher, get_bench_args(&[&program]));
    }

    #[divan::bench(args = [24])]
    fn recursive_calls(bencher: Bencher, n: usize) {
        let program = format!(
            "function fib(n) {{ return n < 2 ? n : fib(n - 1) + fib(n - 2) }} \
             BEGIN {{ print fib({n}) }}"
        );
        bench_awk(bencher, get_bench_args(&[&program]));
    }

    #[divan::bench(args = [50_000])]
    fn indirect_calls(bencher: Bencher, iterations: usize) {
        let program = format!(
            "function a(x) {{ return x + 1 }} function b(x) {{ return x * 2 }} \
             BEGIN {{ for (i = 0; i < {iterations}; i++) {{ f = i % 2 ? \"a\" : \"b\"; s += @f(i) }} \
             print s }}"
        );
        bench_awk(bencher, get_bench_args(&[&program]));
    }

    #[divan::bench(args = [20_000])]
    fn string_append(bencher: Bencher, iterations: usize) {
        let program =
            format!("BEGIN {{ for (i = 0; i < {iterations}; i++) s = s \"x\"; print length(s) }}");
        bench_awk(bencher, get_bench_args(&[&program]));
    }

    #[divan::bench(args = [50_000])]
    fn number_to_string(bencher: Bencher, iterations: usize) {
        let program = format!("BEGIN {{ for (i = 0; i < {iterations}; i++) print i, i / 7 }}");
        bench_awk(bencher, get_bench_args(&[&program]));
    }

    #[divan::bench(args = [20_000])]
    fn string_builtins(bencher: Bencher, num_lines: usize) {
        let file = records(num_lines, ' ');
        bench_awk(
            bencher,
            get_bench_args(&[
                &"{ print toupper($2), tolower($3), substr($4, 7, 3), index($0, \"index\"), length($4) }",
                &file,
            ]),
        );
    }

    #[divan::bench(args = [50_000])]
    fn numeric_builtins(bencher: Bencher, iterations: usize) {
        let program = format!(
            "BEGIN {{ for (i = 1; i <= {iterations}; i++) \
             s += int(sqrt(i)) + sin(i) + log(i) + xor(and(i, 255), lshift(i, 2)); print s }}"
        );
        bench_awk(bencher, get_bench_args(&[&program]));
    }
}

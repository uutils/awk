# Contributing to uutils awk

Hi! Welcome to uutils awk!

Thanks for wanting to contribute to this project! This document explains
everything you need to know to contribute. Before you start make sure to also
check out these documents:

- Our community's [CODE_OF_CONDUCT.md](./CODE_OF_CONDUCT.md).
- Our [Review Guidelines](https://uutils.org/reviews/) for what we expect
  from a pull request and how reviews are done.

Now follows a very important warning:

> [!WARNING]
> uutils is original code and cannot contain any code from GNU or other
> implementations. This means that **we cannot accept any changes based on
> the GNU source code**. To make sure that cannot happen, **you cannot link
> to the GNU source code** either. It is however possible to look at other
> implementations under a BSD or MIT licenses.

Finally, feel free to join our [Discord](https://discord.gg/wQVJbvJ)!

## Getting Oriented

- `lexer/` and `parser/` contain the parsing code.
- `interpreter/` implements a sans-io awk virtual machine.
- `src/` contains the CLI code and VM driver.
- `tests/` contains the integration tests, split by topic in
  `tests/by-util/test_awk/`.

## Design Goals

We have the following goals with our development:

- **Compatible**: The utilities should be a drop-in replacement for gawk.
- **Cross-platform**: All utilities should run on as many of the supported
  platforms as possible.
- **Reliable**: The utilities should never unexpectedly fail.
- **Performant**: Our utilities should be written in fast idiomatic Rust. We aim
  to match or exceed the performance of the GNU utilities.
- **Well-tested**: We should have a lot of tests to be able to guarantee
  reliability and compatibility. Code coverage should not regress; new
  behavior should come with tests that cover it.

## How to Help

There are several ways to help and writing code is just one of them. Reporting
issues and writing documentation are just as important as writing code.

### Reference version of gawk

We try to stay compatible with the latest stable release of GNU AWK (gawk for
short), and sometimes backport changes from the master branch as well.

Since many Linux distributions ship an older gawk build, for general testing it
is necessary to download the latest version from GNU's mirrors or compile it.

### Reporting Issues

We can't fix bugs we don't know about, so good issues are super helpful! Here
are some tips for writing good issues:

- If you find a bug, make sure it's still a problem on the `main` branch.
- Search through the existing issues to see whether it has already been
  reported.
- Make sure to include all relevant information, such as:
  - Which version or commit hash of uutils did you check?
  - Which version of gawk are you comparing with?
  - Did you test against the latest version of gawk?
  - What platform are you on?
  - The output of `rustc -Vv`.
- Provide a way to reliably reproduce the issue.
- Be as specific as possible!
- Please provide the output with LANG=C, except for locale-related bugs.

### Writing Documentation

There's never enough documentation. If you come across any documentation that
could be improved, feel free to submit a PR for it!

### Writing Code

If you want to submit a PR, make sure that you've discussed the solution with
the maintainers beforehand. We want to avoid situations where you put a lot of
work into a fix that we can't merge! If there's no issue for what you're trying
to fix yet, make one _before_ you start working on the PR.

Generally, we try to follow what GNU is doing in terms of options and behavior.
It is recommended to look at the gawk manual
[on the web](https://www.gnu.org/software/gawk/manual/gawk.html),
or locally using `info <utility>`). It is more in depth than the man pages and
provides a good description of available features and their implementation
details. But remember, you cannot look at the GNU source code!

Also remember that we can only merge PRs which pass our test suite, follow
rustfmt, and do not have any warnings from clippy. Be sure to also read
about our [Rust style](#our-rust-style).

## Our Rust Style

We want uutils to be written in idiomatic Rust, so here are some guidelines to
follow. Some of these are aspirational, meaning that we don't do them correctly
everywhere in the code. If you find violations of the advice below, feel free to
submit a patch!

### Don't `panic!`

utils awk should be very reliable. This means that we should never `panic!`.
Therefore, you should avoid using `println!`, `.unwrap()` and `panic!`.
Sometimes the use of `unreachable!` can be justified with a comment explaining
why that code is unreachable.

### Don't `exit`

We want uutils to be embeddable in other programs. This means that no function
in uutils should exit the program. Doing so would also lead to code with more
confusing control flow. Avoid therefore `std::process::exit` and similar
functions which exit the program early.

### `unsafe`

If need to write code with `unsafe`, make sure to read the
[Rustonomicon](https://doc.rust-lang.org/nomicon/intro.html) and annotate the
calls with `// SAFETY:` comments explaining why the use of `unsafe` is sound.

### Macros

Macros can be a great tool, but they are also usually hard to understand. They
should be used sparingly. Make sure to explore simpler options before you reach
for a solution involving macros.

### `str`, `OsStr` & `Path`

Rust has many string-like types, and sometimes it's hard to choose the right
one. It's tempting to use `str` (and `String`) for everything, but that is not
always the right choice for uutils, because we need to support invalid UTF-8,
just like the gawk. For example, paths on Linux might not be valid
UTF-8! Whenever we are dealing with paths, we should therefore stick with
`OsStr` and `Path`. Make sure that you only convert to `str`/`String` if you
know that something is always valid UTF-8. If you need more operations on
`OsStr`, you can use the [`bstr`](https://docs.rs/bstr/latest/bstr/) crate.
For environment variables, prefer `OsStr`-based APIs such as `env::var_os` to
preserve non-UTF-8 values.

### Doc-comments

We use rustdoc for our documentation, so it's best to follow
[rustdoc's guidelines](https://doc.rust-lang.org/rustdoc/how-to-write-documentation.html#documenting-components).
Make sure that your documentation is not just repeating the name of the
function, but actually giving more useful information.

### Other comments

Comments should be written to _explain_ the code, not to _describe_ the code.
Try to focus on explaining _why_ the code is the way it is. If you feel like you
have to describe the code, that's usually a sign that you could improve the
naming of variables and functions.

If you edit a piece of code, make sure to update any comments that need to
change as a result. The only thing worse than having no comments is having
outdated comments!

## AI policy

AI-assisted contributions are allowed, but the same standards apply as for
any other patch. If you use an AI tool to help write a change, you are still
responsible for it: you should understand every line you submit and be able
to explain and justify the change in review. uutils awk shares the [Rust
Project's LLM policy](https://forge.rust-lang.org/policies/llm-usage.html)
where applicable.

This policy is a bit stricter than uutils coreutils' policy because uutils awk
is still under heavy development. At the moment, AI contributions have the habit
of implementing whole missing features in giant diffs full of comment slop,
which is undesirable.

**Note:** Be especially careful that the output is not derived from gawk
or other GPL code - AI assistants are trained on GPL sources despite their
licensing, and can reproduce them verbatim, which this project cannot accept.
Keep patches small and focused so they are easy to review, and self-review
the diff carefully before opening a pull request; reviewers are there to
double-check a human's work, not an LLM's output.

## Git Etiquette

To ensure easy collaboration, we have guidelines for using Git and GitHub.

### Commits

- Make small and atomic commits.
- Keep a clean history of commits.
- Write concise, informative commit messages.
- Do not unnecessarily move items around in the code. This makes the changes
  much harder to review. If you do need to move things around, do that in a
  separate commit.

### PRs

- Make the titles of PRs descriptive.
  - This means describing the problem you solve. For example, do not write
    `Fix #1234`, but `fix(interpreter): add call stack overflow checks`.
- Keep PRs small and self-contained. A set of small PRs is much more likely to
  get merged quickly than one large PR. If you have a large change to submit,
  consider using [`gh stack`](https://github.com/github/gh-stack) to split it
  into a series of stacked PRs that are easier to review.
- Make sure the CI passes (up to intermittently failing tests).
- You know your code best, that's why it's best if you can solve merge conflicts
  on your branch yourself.
  - It's up to you whether you want to use `git merge main` or
    `git rebase main`, but the latter is preferred.
  - Feel free to ask for help with merge conflicts.
- You do not need to ping maintainers to request a review immediately after
  - submission. If you do not get a response to your patch within a few days, it
  - is fine to request a review. If after a week your patch has still not been
  - reviewed, we recommend that you ping the maintainers on our Discord channel
  - in `#awk-chat`.

## Platforms

We take pride in supporting many operating systems and architectures. Any code
you contribute must at least compile without warnings for all platforms in the
CI. However, you can use `#[cfg(...)]` attributes to create platform dependent
features.

## Other implementations

awk has different implementations, with different levels of
completions; gawk keeps track of these [in their manual].

However, when reimplementing the tools/options in Rust, don't read their source
codes when they are using reciprocal licenses (ex: GNU GPL, GNU LGPL, etc).

[in their manual]: https://www.gnu.org/software/gawk/manual/html_node/Other-Versions.html

## Licensing

uutils awk is distributed under the terms of either the MIT License or the
Apache v2.0 License at your option; see the two `LICENSE` files for details.
This is a permissive license, which allows the software to be used with few
restrictions.

Copyrights in the uutils project are retained by their contributors, and no
copyright assignment is required to contribute.

If you wish to add or change dependencies as part of a contribution to the
project, a tool like `cargo-license` can be used to show their license details.
The following types of license are acceptable:

- MIT License
- Dual- or tri-license with an MIT License option ("Apache-2.0 or MIT" is a
  popular combination)
- "MIT equivalent" license (2-clause BSD, 3-clause BSD, ISC)
- License less restrictive than the MIT License (CC0 1.0 Universal)
- Apache License version 2.0

Licenses we will not use:

- An ambiguous license, or no license
- Strongly reciprocal licenses (GNU GPL, GNU LGPL)

If you wish to add a reference but it doesn't meet these requirements, please
raise an issue to describe the dependency.

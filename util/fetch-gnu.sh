#!/bin/bash -e
# This file is part of the uutils awk package.
#
# For the full copyright and license information, please view the LICENSE
# file that was distributed with this source code.
#
# Download and extract the upstream GNU awk (gawk) release tarball into the
# current directory. Run it from an (empty) directory that will hold the gawk
# tree, e.g.:
#
#   mkdir -p ../gnu.awk && (cd ../gnu.awk && bash ../awk/util/fetch-gnu.sh)
#
# The extracted tree ships gawk's own testsuite under test/ (a GPL Makefile.am
# plus the .awk programs, .in inputs and .ok expected outputs). We never copy
# that tree into our repo; util/run-gnu-testsuite.sh drives gawk's own
# `make check` against the Rust awk binary, fetched fresh at test time.
set -e
ver="5.4.2"
sha256="b95e4909533b5f988c6b5e5539b3b3ddf76e7d7df02ca2e5b5b7d6f62db78e6a"
curl -fsSL "https://github.com/uutils/thirdparty-artifacts/releases/download/gawk-${ver}/gawk-${ver}.tar.xz" -o gawk.tar.xz
echo "${sha256}  gawk.tar.xz" | sha256sum -c
tar --strip-components=1 -xJf gawk.tar.xz

#!/bin/sh
# Lay out an installed Teramim under PREFIX (what `make install` and the
# release archives contain):
#   bin/tera, bin/tera-guild, bin/tera-repl
#   share/tera/runtime, share/tera/export   the kernel's Scheme half, the exporter
#   share/tera/tera.rvi                     the bootstrap image (the compiler)
#   share/tera/guile/3.0                    Guile's modules, from the image
#   lib/tera/guile/3.0                      Guile's procedure documentation
#   share/doc/tera                          the manual and the guide for agents
#   share/guile/site/3.0                    the site directory, Guile's own
# No `guile` or `guild` name: stock Guile can share the prefix. The tree
# can be moved: tera finds everything from its own place.
# Usage: tools/install.sh PREFIX IMAGE     (TERA names the built binary)
set -e
cd "$(dirname "$0")/.."
prefix=${1:?usage: tools/install.sh PREFIX IMAGE}
image=${2:?usage: tools/install.sh PREFIX IMAGE}
TERA=${TERA:-rvm/target/release/tera}
mkdir -p "$prefix/bin" "$prefix/share/tera" "$prefix/share/doc/tera" "$prefix/share/guile/site/3.0"
# Through a temporary name: a running tera keeps its old file.
cp "$TERA" "$prefix/bin/tera.new" && chmod 755 "$prefix/bin/tera.new" && mv "$prefix/bin/tera.new" "$prefix/bin/tera"
# macOS: the hardened runtime, with the JIT's entitlement, before anything runs it.
[ "$(uname)" = Darwin ] && tools/codesign-macos.sh "$prefix/bin/tera"
for command in tera-guild tera-repl; do
  cp tools/$command "$prefix/bin/$command" && chmod 755 "$prefix/bin/$command"
done
rm -rf "$prefix/share/tera/runtime" "$prefix/share/tera/export" "$prefix/share/tera/guile" "$prefix/lib/tera"
cp -R runtime export "$prefix/share/tera/"
cp "$image" "$prefix/share/tera/tera.rvi"
cp docs/manual.md docs/agents.md "$prefix/share/doc/tera/"
"$TERA" --image unpack "$image" "$prefix"
echo "installed Teramim in $prefix"

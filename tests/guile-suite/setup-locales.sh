#!/bin/sh
# Generate the locales Guile's test-suite and the locale differential
# tests use (Debian/Ubuntu); without them about 600 reference tests
# report UNRESOLVED instead of passing.
set -e
# (A container job runs as root and has no sudo.)
sudo=$(command -v sudo || true)
$sudo apt-get update -qq
$sudo apt-get install -y -qq locales >/dev/null
for l in en_US fr_FR tr_TR sv_SE el_GR de_DE cs_CZ; do echo "$l.UTF-8 UTF-8"; done | $sudo tee /etc/locale.gen >/dev/null
printf 'fr_FR ISO-8859-1\nen_US ISO-8859-1\n' | $sudo tee -a /etc/locale.gen >/dev/null
$sudo locale-gen >/dev/null

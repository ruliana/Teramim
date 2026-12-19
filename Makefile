# Teramim: build, install, release archive.
#   make                 build rvm/target/release/tera
#   make install         install under PREFIX (default /usr/local); DESTDIR is honoured
#   make dist            build/tera-VERSION-TARGET.tar.gz, an installed tree to unpack anywhere
#   make check           the differential tests
# The bootstrap image (the compiler, compiled) is built by stock Guile
# 3.0.12 (tools/bootstrap.sh); on a machine without Guile pass one from a
# release: make install IMAGE=tera.rvi
PREFIX ?= /usr/local
DESTDIR ?=
TERA := rvm/target/release/tera
IMAGE ?= build/tera.rvi
VERSION := $(shell sed -n 's/^version = "\(.*\)"/\1/p' rvm/Cargo.toml | head -1)
TARGET := $(shell rustc -vV | sed -n 's/^host: //p')
DIST := tera-$(VERSION)-$(TARGET)

.PHONY: all build install dist check
all: build

build:
	cargo build --release --manifest-path rvm/Cargo.toml

build/tera.rvi: build
	tools/bootstrap.sh build/boot
	cp build/boot/stage2.rvi $@

install: build $(IMAGE)
	tools/install.sh "$(DESTDIR)$(PREFIX)" "$(IMAGE)"

dist: build $(IMAGE)
	rm -rf "build/$(DIST)"
	tools/install.sh "build/$(DIST)" "$(IMAGE)"
	cp README.md COPYING COPYING.LESSER "build/$(DIST)/"
	tar -C build -czf "build/$(DIST).tar.gz" "$(DIST)"
	@echo "build/$(DIST).tar.gz"

check: build
	tests/run-diff.sh

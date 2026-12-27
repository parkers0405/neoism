.DEFAULT_GOAL := build
PYTHON ?= python3
.PHONY: build run dev install check test docs docs-init docs-check
docs-init:
	git submodule update --init --recursive vendor/neoism-docs
docs:
	node scripts/build-docs.mjs
docs-check:
	node --test scripts/build-docs.test.mjs
build:
	bash scripts/dev-neoism.sh build
run:
	bash scripts/dev-neoism.sh release
dev:
	bash scripts/dev-neoism.sh dev
check:
	bash scripts/dev-neoism.sh check
test:
	bash scripts/dev-neoism.sh test

install:
	$(PYTHON) scripts/build-rune-release.py --install-linux

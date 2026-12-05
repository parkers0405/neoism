.DEFAULT_GOAL := build
GPUIX_TARGETS := gpuix-build gpuix-run gpuix-dev gpuix-check gpuix-test
.PHONY: build run dev install check test docs docs-init docs-check $(GPUIX_TARGETS) gpuix-install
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

$(GPUIX_TARGETS): gpuix-%:
	bash scripts/gpuix.sh $*

# Compatibility: the source installer still installs the legacy Linux preview.
install gpuix-install:
	./install.sh

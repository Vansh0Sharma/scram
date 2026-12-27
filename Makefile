MODEL ?= $(HOME)/.cache/scram/all-MiniLM-L6-v2-c9745ed
PROFILE ?= smoke
OUT ?= target/reliability/$(PROFILE)-$(shell date +%Y%m%d-%H%M%S)
REF ?= $(shell git branch --show-current)

.PHONY: fast test smoke tools bench reliability release-check
fast:
	cargo fmt --check
	cargo clippy --locked --all-targets -- -D warnings
	python3 -B -m unittest discover benchmarks

test:
	cargo test --locked

smoke:
	cargo run --locked -- --mock --budget 1.00 --max-tool-repeats 3
	cargo run --locked -- --mock --budget 1.00 --strict-reserve

tools:
	cargo build --release --locked
	cargo build --release --locked --manifest-path benchmarks/Cargo.toml

bench: tools
	python3 -B benchmarks/run.py quick --binary target/release/scram

reliability: tools
	python3 -B benchmarks/reliability.py "$(PROFILE)" --binary target/release/scram --model "$(MODEL)" --out "$(OUT)"

release-check:
	gh workflow run linux-release-check.yml --ref "$(REF)"

# Makefile for the on-premise version of api.nvisy.com

ifneq (,$(wildcard ./.env))
	include .env
	export
endif

# PostgreSQL connection URL for diesel CLI.
POSTGRES_URL ?= postgresql://postgres:postgres@localhost:5432/postgres

# Diesel CLI version. `print-schema` output depends on it (2.4 marks Postgres
# enum types `#[diesel(enum_type)]`, which the enum derives need), so everyone
# regenerates the schema with the same one.
DIESEL_CLI_VERSION = 2.4.0

# Generated database schema file (produced by `diesel print-schema`).
SCHEMA_OUTPUT = ./crates/nvisy-postgres/src/schema.rs

# Auth secret keys.
PRIVATE_KEY_FILE = private.pem
PUBLIC_KEY_FILE = public.pem
ENCRYPTION_KEY_FILE = encryption.key

# Shell-level logger (expands to a printf that runs in the shell).
define log
printf "[%s] [MAKE] [$(MAKECMDGOALS)] $(1)\n" "$$(date '+%Y-%m-%d %H:%M:%S')"
endef

.DEFAULT_GOAL := help

.PHONY: help
help: ## Lists the available commands.
	@grep -hE '^[a-zA-Z0-9_-]+:.*?## .*$$' $(MAKEFILE_LIST) \
		| sort \
		| awk 'BEGIN {FS = ":.*?## "} {printf "  \033[36m%-22s\033[0m %s\n", $$1, $$2}'

.PHONY: install-tools
install-tools: # Installs tools required for the repo.
	@$(call log,Checking Diesel CLI...)
	@installed=$$(diesel --version 2>/dev/null | awk '/Version:/ {print $$2}'); \
	if [ "$$installed" != "$(DIESEL_CLI_VERSION)" ] || ! diesel --version | grep -q postgres; then \
		$(call log,Installing Diesel CLI $(DIESEL_CLI_VERSION) with PostgreSQL support (found: $${installed:-none})...); \
		cargo install diesel_cli --version $(DIESEL_CLI_VERSION) --no-default-features --features postgres --locked --force || exit 1; \
		$(call log,Diesel CLI installed successfully.); \
	else \
		$(call log,Diesel CLI $(DIESEL_CLI_VERSION) already available.); \
	fi

.PHONY: check-diesel
check-diesel:
	@installed=$$(diesel --version 2>/dev/null | awk '/Version:/ {print $$2}'); \
	if [ "$$installed" != "$(DIESEL_CLI_VERSION)" ]; then \
		$(call log,Diesel CLI $(DIESEL_CLI_VERSION) is required (found: $${installed:-none}). Run make install-tools.); \
		exit 1; \
	fi

.PHONY: install-all
install-all: install-tools ## Installs all dependencies.
	@$(call log,Making scripts executable...)
	@chmod +x scripts/*.sh
	@$(call log,Scripts made executable!)

.PHONY: generate-env-example
generate-env-example: ## Regenerates .env.example from the config structs.
	@$(call log,Regenerating .env.example from the clap config tree...)
	@ENV_EXAMPLE_WRITE=1 cargo test -p nvisy-cli --all-features env_example
	@$(call log,.env.example regenerated successfully.)

.PHONY: generate-env
generate-env: ## Migrates .env to match .env.example (adds new, keeps existing, prunes legacy).
	@$(call log,Migrating .env from .env.example...)
	@./scripts/migrate-env.sh
	@$(call log,.env migration complete.)

.PHONY: generate-keys
generate-keys: ## Generates auth key pair and encryption key.
	@$(call log,Deleting previously generated keys...)
	@rm -f $(PRIVATE_KEY_FILE) $(PUBLIC_KEY_FILE) $(ENCRYPTION_KEY_FILE)
	@$(call log,Previously generated keys deleted.)
	@$(call log,Generating private key...)
	@openssl genpkey -algorithm ed25519 -out $(PRIVATE_KEY_FILE)
	@$(call log,Private key generated successfully.)
	@$(call log,Generating public key...)
	@openssl pkey -in $(PRIVATE_KEY_FILE) -pubout -out $(PUBLIC_KEY_FILE)
	@$(call log,Public key generated successfully.)
	@$(call log,Generating encryption key...)
	@head -c 32 /dev/urandom > $(ENCRYPTION_KEY_FILE)
	@$(call log,Encryption key generated successfully.)

.PHONY: generate-migrations
generate-migrations: check-diesel ## Regenerates the Postgres migrations and database schema.
	@$(call log,Deleting a generated database schema file...)
	@rm -f $(SCHEMA_OUTPUT)
	@$(call log,Database schema file deleted.)
	@$(call log,Running migrations...)
	@DATABASE_URL=$(POSTGRES_URL) diesel migration run
	@$(call log,Migrations applied successfully.)
	@$(call log,Printing database schema...)
	@DATABASE_URL=$(POSTGRES_URL) diesel print-schema > $(SCHEMA_OUTPUT)
	@$(call log,Schema updated successfully in $(SCHEMA_OUTPUT))

.PHONY: clear-migrations
clear-migrations: check-diesel ## Reverts all database migrations.
	@$(call log,Reverting all migrations...)
	@while DATABASE_URL=$(POSTGRES_URL) diesel migration list | grep -q "\\[X\\]"; do \
		$(call log,Reverting migration...); \
		if ! DATABASE_URL=$(POSTGRES_URL) diesel migration revert; then \
			$(call log,Revert failed; aborting to avoid an infinite loop.); \
			exit 1; \
		fi; \
	done
	@$(call log,All migrations reverted successfully.)

.PHONY: reset
reset: ## Resets Docker containers (down -v, then up -d).
	@$(call log,Stopping and removing Docker containers and volumes...)
	@docker compose -f ./docker/compose.yaml down -v
	@$(call log,Starting Docker containers...)
	@docker compose -f ./docker/compose.yaml up -d
	@$(call log,Docker containers reset successfully.)

# Inference services to start alongside the server. Set NER=1, OCR=1, and/or
# STT=1 to bring up that bento (first run downloads its model). The `run` recipe
# below starts the matching compose profiles and generates an engine config
# naming only the services that are up; with none set, the server runs the
# built-in pattern recognizers only.
INFERENCE_PROFILES := $(if $(NER),--profile ner) $(if $(OCR),--profile ocr) $(if $(STT),--profile stt)
INFERENCE_SERVICES := $(if $(NER),ner) $(if $(OCR),ocr) $(if $(STT),stt)

.PHONY: run
run: ## Runs the server (NATS, Postgres, RustFS first). Set NER=1, OCR=1, and/or STT=1 to also start that inference service.
	@$(call log,Starting Postgres, NATS, and RustFS...)
	@docker compose -f ./docker/compose.yaml up -d --wait postgres nats rustfs
	@$(call log,Provisioning the blob store bucket...)
	@docker compose -f ./docker/compose.yaml up --exit-code-from rustfs-init rustfs-init
ifneq ($(strip $(INFERENCE_PROFILES)),)
	@$(call log,Starting inference services (first run downloads their models)...)
	@docker compose -f ./docker/compose.yaml $(INFERENCE_PROFILES) up -d --wait $(INFERENCE_SERVICES)
endif
	@$(call log,Starting server... (output also written to latest.log))
	@# Tee via process substitution rather than a pipe: a pipe would put `tee`
	@# in the foreground process group, so Ctrl+C (SIGINT) kills `tee` first and
	@# the server's stdout becomes a broken pipe — its graceful-shutdown logs are
	@# then lost and, under `pipefail`, the recipe reports exit 130. With `> >(tee)`
	@# the server owns the terminal and receives the signal directly; its shutdown
	@# runs and is logged, and the process exits cleanly.
	@# The engine config is generated from the enabled services, so it always
	@# matches the running stack and its resolved ports; no config file is used
	@# when none are enabled.
	@bash -c '\
		set -o pipefail; \
		engine_env=; \
		if [ -n "$(strip $(INFERENCE_PROFILES))" ]; then \
			engine_config=$$(mktemp); \
			trap "rm -f \"$$engine_config\"" EXIT; \
			NER=$(if $(NER),1) OCR=$(if $(OCR),1) STT=$(if $(STT),1) ./scripts/gen-engine-config.sh > "$$engine_config"; \
			engine_env="ENGINE_CONFIG_FILEPATH=$$engine_config"; \
		fi; \
		env $$engine_env cargo run --features dotenv --bin nvisy-cli > >(tee latest.log) 2>&1'

.PHONY: generate-all
generate-all: generate-env generate-keys generate-migrations

.PHONY: all
all: install-all generate-all

# CI Commands (mirror GitHub Actions)
.PHONY: ci
ci: ## Runs all CI checks locally (check, fmt, clippy, test, docs).
	@$(call log,Running cargo check...)
	@cargo check --all-features --workspace
	@$(call log,Checking code formatting...)
	@cargo +nightly fmt --all -- --check
	@$(call log,Running clippy...)
	@cargo clippy --all-targets --all-features --workspace -- -D warnings
	@$(call log,Running tests...)
	@cargo test --all-features --workspace
	@$(call log,Building documentation...)
	@RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features --workspace
	@$(call log,All CI checks passed!)

.PHONY: fmt
fmt: ## Fixes code formatting.
	@$(call log,Fixing code formatting...)
	@cargo +nightly fmt --all
	@$(call log,Formatting fixed!)

# Security Commands (mirror GitHub Actions)
.PHONY: security
security: ## Runs security checks locally (cargo deny).
	@$(call log,Running cargo deny...)
	@cargo deny check all
	@$(call log,All security checks passed!)

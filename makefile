BRANCH ?= main
COMMAND ?= undefined
PROFILE ?= local-db
COMPOSE_TEST = docker compose -f tests/compose.yml

.PHONY: ci build initialization lint test test-up test-down server migrate

build initialization:
	cargo build --locked --release

lint:
	cargo fmt --all -- --check
	cargo clippy --locked --all-targets -j 2 -- -D warnings

ci: lint test

run:
	cargo run --locked -- serve

migrate:
	cargo run --locked -- migrate up

test-up:
	$(COMPOSE_TEST) up -d --build --wait
	curl --retry 30 --retry-all-errors --retry-delay 1 -fsS http://127.0.0.1:53148/api/health

test: test-up
	set -a; . ./tests/fixture.env; set +a; cargo test --locked -j 2 --no-fail-fast -- --test-threads=1

test-down:
	$(COMPOSE_TEST) down

.PHONY: run deploy deploy-test start-all server-test down down-test clean network minio-up minio-down minio-network git command help

deploy: server

deploy-test: server-test

start-all: minio-up server

server:
	@echo "Building and starting server container..."
	docker-compose -f docker-compose.prod.yml -p sep-erp \
		--profile $(PROFILE) --env-file env/.production.env up -d --force-recreate --build

server-test:
	@echo "Building and starting server container..."
	docker-compose -f docker-compose.test.yml -p sep-erp-test \
		 --env-file env/test/.production.env up -d --force-recreate --build

down:
	@echo "Stopping and removing existing containers..."
	docker-compose -f docker-compose.prod.yml -p sep-erp --env-file env/.production.env down --volumes

down-test:
	@echo "Stopping and removing existing containers..."
	docker-compose -f docker-compose.test.yml -p sep-erp-test --env-file env/test/.production.env down --volumes

clean:
	@echo "Cleaning up unused containers, networks, and images..."
	docker system prune -f --all --volumes
	@echo "Cleanup completed"

network:
	@if ! docker network inspect custom_network >/dev/null 2>&1; then \
		echo "Creating network 'custom_network'..."; \
		docker network create \
			--driver bridge \
			--subnet=172.30.0.0/16 \
			--gateway=172.30.0.1 \
			custom_network; \
	else \
		echo "Network 'custom_network' already exists"; \
	fi

minio-up:
	@echo "Starting MinIO containers..."
	@make minio-network
	@make minio-down
	@make clean
	docker-compose -f docker-compose.minio.yml -p sep-erp-minio \
		 --env-file env/.minio.env up -d --force-recreate

minio-down:
	@echo "Stopping and removing MinIO containers..."
	docker-compose -f docker-compose.minio.yml -p sep-erp-minio --env-file env/.minio.env down --volumes

minio-network:
	@if ! docker network inspect minio-network >/dev/null 2>&1; then \
		echo "Creating network 'minio-network'..."; \
		docker network create \
			minio-network; \
	else \
		echo "Network 'minio-network' already exists"; \
	fi

git:
	@if git ls-remote --exit-code --heads origin $(BRANCH); then \
		echo "Branch $(BRANCH) exists, proceeding..."; \
		git fetch origin $(BRANCH); \
		git checkout $(BRANCH); \
		git reset --hard origin/$(BRANCH); \
	else \
		echo "Branch $(BRANCH) does not exist, defaulting to 'main'"; \
		git fetch origin main; \
		git checkout main; \
		git reset --hard origin/main; \
	fi



command:
	@if [ "$(COMMAND)" = "undefined" ]; then \
		echo "Error: COMMAND is not specified. Usage: make command COMMAND='your_command'"; \
		exit 1; \
	fi
	@if [ "$(PROFILE)" = "local-db" ]; then \
		docker exec -it sep-erp_app_instance1_local_db_1 $(COMMAND); \
	else \
		docker exec -it sep-erp_app_instance1_1 $(COMMAND); \
	fi

help:
	@echo "make build | run | lint | test | test-down | deploy | deploy-test"

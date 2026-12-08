# Сеп-бот (sep-bot)

**Бот-шлюз** для корпоративного чата **sep-chat**. Даёт боту Telegram-подобный опыт: с ботом
можно общаться откуда угодно через SDK или HTTP, а сам бот говорит с чатом через надёжную шину
**RabbitMQ** (durable-очереди, ack/redelivery — переживает реконнекты и рестарты).

```
код разработчика → @pksep/bot-api (SDK) → [HTTP /bot{token}/{method}] → sep-bot
                                                                           │  RabbitMQ
                                            chat.events (события чата) ◄────┤
                                            bot.commands (RPC-команды)  ────► chat_server → чат
```

- **Наружу** (для разработчиков ботов): Telegram-style Bot API — `getMe`, `sendMessage`,
  `editMessageText`, `deleteMessage`, `getUpdates` (long-polling), `setWebhook`, `sendDocument`/`sendPhoto`, …
- Повторный вызов `setMyCommands` с тем же нормализованным списком возвращает успех и сохраняет прежнее время изменения бота. Изменением считается и новый порядок команд.
- В `sendMessage` можно передать до 100 идентификаторов пользователей в массиве `tagged_user_ids`. Шлюз передаёт упоминания чат-серверу вместе с текстом.
- **Внутрь** (к chat_server): RabbitMQ, exchanges `chat.events` (pub/sub) и `bot.commands` (RPC).
- Полная архитектура — в [`../ARCHITECTURE.md`](../ARCHITECTURE.md).

Связанные пакеты: **`@pksep/bot-api`** (клиентская библиотека) и **`@pksep/contracts`** (общие типы и константы шины).

## Запуск сервера

Для сборки из исходников нужны Rust с Cargo, CMake, компилятор C/C++ и tar. Сервер использует PostgreSQL для хранения ботов и обновлений, RabbitMQ для связи с чат-сервером и Redis для доставки уведомлений. Прямая загрузка файлов использует MinIO.

Скопируйте `env/.development.env.example` в `env/.development.env`. Укажите адреса своей инфраструктуры, `JWT_SECRET` для проверки владельца бота и `BOT_TOKEN_ENCRYPTION_KEY` из 32 байт в шестнадцатеричной записи. При `SEP_BOT_ENV=development` сервер загрузит этот файл. Переменные процесса имеют приоритет.

```sh
SEP_BOT_ENV=development cargo run --locked -- serve
```

По умолчанию сервер слушает порт 3001. Проверка состояния доступна по `/api/health`, описание API по `/api/docs`, панель очереди по `/api/queues`, тестовый клиент по `/bot-tester.html`. При сборке Cargo распаковывает готовые браузерные ресурсы из `assets/browser.tar.gz`. Docker включает их в образ. В архиве находятся Swagger UI 5.17.14 и Bull Board UI 6.20.3 с лицензиями.

## Сборка

```sh
cargo build --release --locked
docker build -t sep-bot .
```

## Миграции

```bash
sep-bot migrate up
sep-bot migrate down
sep-bot migrate status
```

---

# Деплой в Kubernetes (для DevOps)

Образ собирается из `Dockerfile-kuber`. Контейнер запускает `sep-bot serve`, применяет миграции и слушает `PORT`. В примере конфигурации Kubernetes используется порт 5000.

При обычном запуске `RUN_DB_SETUP=false` сохраняет данные. При `RUN_DB_SETUP=true` сервис завершает соединения с выбранной базой, удаляет её и создаёт заново перед миграциями. Этот режим предназначен для явной переинициализации пустого окружения.

## 1. Сборка и публикация образа

```bash
docker build -f Dockerfile-kuber \
  --build-arg ENV_FILE=.production.env \
  -t <registry>/sep-bot:<tag> .
docker push <registry>/sep-bot:<tag>
```

`ENV_FILE` копирует `env/<ENV_FILE>` внутрь образа как `env/.production.env`. В k8s лучше **не**
зашивать секреты в образ, а прокидывать env из `Secret` (см. ниже) — тогда `ENV_FILE` можно оставить
шаблоном-плейсхолдером.


## 2. Инфраструктура

В `kuber/infra` лежит общий Helm-чарт (`infra-chart`) — поднимает **Postgres + Redis**
(StatefulSet'ы). Креды в `kuber/infra/values.yaml` дефолтные (`erp_user/erp_pass`) — **поменять**.

```bash
helm upgrade --install sep-infra ./kuber/infra -n sep --create-namespace \
  --set postgres.password=<СГЕНЕРИРОВАТЬ>
```

> Чарт **НЕ** содержит **RabbitMQ** — он общий с chat_server, его поднимают/подключают отдельно.
> БД `sep_bot` создать заранее (или однократно `RUN_DB_SETUP=true` на первом деплое).

## 3. Секрет с переменными окружения

```bash
kubectl -n sep create secret generic sep-bot-env \
  --from-literal=PORT=5000 \
  --from-literal=SEP_BOT_ENV=production \
  --from-literal=DATABASE_URL='postgres://user:pass@postgres:5432/sep_bot' \
  --from-literal=RABBITMQ_URL='amqp://user:pass@rabbitmq:5672' \
  --from-literal=REDIS_URL='redis://redis:6379' \
  --from-literal=JWT_SECRET='<...>' \
  --from-literal=BOT_TOKEN_ENCRYPTION_KEY='<64 hex>' \
  --from-literal=MINIO_DISABLED=true
```

## 4. Деплой приложения (пример манифестов)

В репозитории манифеста приложения нет (есть только инфра-чарт и SSH-CI/CD ниже) — вот рабочий шаблон:

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: sep-bot
  namespace: sep
spec:
  replicas: 2                     # один процесс на реплику
  selector:
    matchLabels: { app: sep-bot }
  template:
    metadata:
      labels: { app: sep-bot }
    spec:
      containers:
        - name: sep-bot
          image: <registry>/sep-bot:<tag>
          ports:
            - containerPort: 5000
          envFrom:
            - secretRef: { name: sep-bot-env }
          env:
            - name: RUN_DB_SETUP   # ⚠️ true ТОЛЬКО на первичной инициализации
              value: "false"
          readinessProbe:
            tcpSocket: { port: 5000 }
            initialDelaySeconds: 20
            periodSeconds: 10
          livenessProbe:
            tcpSocket: { port: 5000 }
            initialDelaySeconds: 40
            periodSeconds: 15
          resources:
            requests: { cpu: "250m", memory: "512Mi" }
            limits:   { cpu: "1",    memory: "2Gi" }
---
apiVersion: v1
kind: Service
metadata:
  name: sep-bot
  namespace: sep
spec:
  selector: { app: sep-bot }
  ports:
    - port: 80
      targetPort: 5000
```

```bash
kubectl apply -f sep-bot.k8s.yaml
kubectl -n sep rollout status deploy/sep-bot
```

> **HTTP-эндпоинта `/health` пока нет** — пробы сделаны по TCP на `:5000`. Для нормальной
> readiness стоит добавить лёгкий `GET /health` (или использовать `GET /api/docs`).

> Количество копий сервера задаёт поле `replicas`. Каждая копия использует общие PostgreSQL, RabbitMQ и Redis.

## CI/CD

`.github/workflows/deploy.yml`: push в **`main`** → вызывает reusable-workflow
`Denis112345/actions/.github/workflows/deploy-template.yml` (`app_name: sp-server`, `deploy_env: dev`),
который по SSH (`DEV_SSH_*` secrets) разворачивает образ на dev-хосте. Для k8s-пайплайна замените этот
шаг на `docker build/push` + `kubectl apply`/`helm upgrade` из разделов выше.

Команды `make deploy` и `make deploy-test` используют файлы Docker Compose и переменные, предоставленные окружением развёртывания.

## Проверки

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
make test
```

Полный прогон поднимает отдельные PostgreSQL, RabbitMQ, Redis, MinIO и Rust-сервер. Инструкции для запуска без Make и для сверки с исходными 57 сценариями находятся в [руководстве по тестированию](doc/decisions/0002-testing-guide.md).

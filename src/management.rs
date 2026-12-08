use crate::{
    App, Error, Input,
    api::{self, copy_keys},
    store::{self, Bot},
    tokens,
};
use axum::{
    Extension, Json,
    extract::{Path, Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub async fn authorize(
    State(app): State<App>,
    mut request: Request,
    next: Next,
) -> Result<Response, Error> {
    let owner = app.jwt.owner(request.headers()).map_err(|_| {
        Error::new(
            401,
            json!({"message":"Пользователь не авторизован, токен не валиден"}),
        )
    })?;
    if !request.uri().path().starts_with("/api/bots/chat-users/")
        && !(1..=5).contains(&owner.get_version_num())
    {
        return Err(Error::http(
            400,
            "Некорректный идентификатор владельца бота",
        ));
    }
    request.extensions_mut().insert(owner);
    Ok(next.run(request).await)
}

fn validate_profile(body: &Value, create: bool) -> Result<(), Error> {
    let mut errors = api::valid_keys(
        body,
        &["username", "displayName", "avatarUrl", "description"],
    );
    if create || !body["username"].is_null() {
        let name = body["username"].as_str().unwrap_or("");
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            errors.push("Username может содержать только a-z, 0-9, _".into());
        }
        api::string_length(&mut errors, &body["username"], "username", 3, 32);
    }
    if create || !body["displayName"].is_null() {
        api::string_length(&mut errors, &body["displayName"], "displayName", 1, 64);
    }
    for key in ["description", "avatarUrl"] {
        if !body[key].is_null() && !body[key].is_string() {
            errors.push(format!("{key} must be a string"));
        }
    }
    if !errors.is_empty() {
        return Err(Error::validation(errors));
    }
    Ok(())
}
pub async fn list(
    State(app): State<App>,
    Extension(owner): Extension<Uuid>,
) -> Result<Json<Value>, Error> {
    let rows = sqlx::query("SELECT * FROM bots WHERE owner_user_id=$1")
        .bind(owner)
        .fetch_all(&app.db)
        .await?;
    let bots = rows
        .into_iter()
        .map(|r| Bot::from_row(r).map(|b| b.public()))
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok(Json(json!({"ok":true,"result":bots})))
}
pub async fn create(
    State(app): State<App>,
    Extension(owner): Extension<Uuid>,
    Input(b): Input,
) -> Result<Response, Error> {
    validate_profile(&b, true)?;
    let name = b["username"].as_str().unwrap_or_default();
    let display = b["displayName"].as_str().unwrap_or_default();
    let mut tx = app.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(name)
        .execute(&mut *tx)
        .await?;
    if sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM bots WHERE username=$1)")
        .bind(name)
        .fetch_one(&mut *tx)
        .await?
    {
        return Err(Error::new(
            409,
            json!("Бот с таким username уже существует"),
        ));
    }
    let mut payload = json!({"nickname":name,"displayName":display,"ex":{"botOwnerUserId":owner}});
    copy_keys(&b, &mut payload, &[("avatarUrl", "avatarUrl")]);
    let account = app.broker.result("bot.create_user", payload).await?;
    let user: Uuid = account["id"]
        .as_str()
        .ok_or_else(Error::internal)?
        .parse()
        .map_err(|_| Error::internal())?;
    let id: i32 =
        sqlx::query_scalar("SELECT nextval(pg_get_serial_sequence('bots','id'))::integer")
            .fetch_one(&mut *tx)
            .await?;
    let token = tokens::issue(id, &app.encryption)?;
    let description = b["description"].as_str();
    sqlx::query("INSERT INTO bots(id,chat_user_id,owner_user_id,username,display_name,description,api_token,api_token_hash) VALUES($1,$2,$3,$4,$5,$6,$7,$8)").bind(id).bind(user).bind(owner).bind(name).bind(display).bind(description).bind(&token.encrypted).bind(&token.hash).execute(&mut *tx).await?;
    app.broker.result("bot.update_user",json!({"id":user,"ex":{"botOwnerUserId":owner,"botId":id,"isBot":true,"botUsername":name}})).await?;
    tx.commit().await?;
    let result = json!({"id":id,"chat_user_id":user,"username":name,"display_name":display,"description":description,"commands":[],"token":token.raw});
    Ok((
        StatusCode::CREATED,
        Json(json!({"ok":true,"result":result})),
    )
        .into_response())
}
pub async fn commands_empty() -> Result<Json<Value>, Error> {
    Err(Error::http(
        400,
        "Не указан идентификатор пользователя-бота",
    ))
}
pub async fn commands(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<Json<Value>, Error> {
    let invalid = || Error::http(400, "Некорректный идентификатор пользователя-бота");
    let id = id.trim();
    let user = Uuid::parse_str(id).map_err(|_| invalid())?;
    if id.len() != 36
        || !(1..=5).contains(&user.get_version_num())
        || user.get_variant() != uuid::Variant::RFC4122
    {
        return Err(invalid());
    }
    let result = store::by_user(&app.db, user).await?.map(
        |b| json!({"id":b.id,"chat_user_id":b.user,"username":b.username,"commands":b.commands}),
    );
    Ok(Json(json!({"ok":true,"result":result})))
}
async fn load(app: &App, owner: Uuid, id: &str) -> Result<Bot, Error> {
    let id = id
        .parse()
        .map_err(|_| Error::http(400, "Validation failed (numeric string is expected)"))?;
    let bot = store::owned(&app.db, id, owner)
        .await?
        .ok_or_else(|| Error::new(404, json!("Бот не найден")))?;
    Ok(bot)
}
pub async fn update(
    State(app): State<App>,
    Extension(owner): Extension<Uuid>,
    Path(id): Path<String>,
    Input(b): Input,
) -> Result<Json<Value>, Error> {
    validate_profile(&b, false)?;
    let bot = load(&app, owner, &id).await?;
    let name = b["username"].as_str().unwrap_or(&bot.username);
    let display = b["displayName"]
        .as_str()
        .map(str::trim)
        .unwrap_or(&bot.display);
    let mut tx = app.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(name)
        .execute(&mut *tx)
        .await?;
    if sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM bots WHERE username=$1 AND id<>$2)")
        .bind(name)
        .bind(bot.id)
        .fetch_one(&mut *tx)
        .await?
    {
        return Err(Error::new(
            409,
            json!("Бот с таким username уже существует"),
        ));
    }
    if ["username", "displayName", "avatarUrl"]
        .iter()
        .any(|k| b.get(*k).is_some())
    {
        let mut payload = json!({"id":bot.user,"ex":{"botOwnerUserId":owner,"botId":bot.id,"isBot":true,"botUsername":name}});
        copy_keys(
            &b,
            &mut payload,
            &[
                ("username", "nickname"),
                ("displayName", "displayName"),
                ("avatarUrl", "avatarUrl"),
            ],
        );
        if b["displayName"].is_string() {
            payload["displayName"] = json!(display);
        }
        app.broker.result("bot.update_user", payload).await?;
    }
    let desc = b
        .get("description")
        .map(|v| v.as_str())
        .unwrap_or(bot.description.as_deref());
    let row=sqlx::query(r#"UPDATE bots SET username=$3,display_name=$4,description=$5,"updatedAt"=now() WHERE id=$1 AND owner_user_id=$2 RETURNING *"#).bind(bot.id).bind(owner).bind(name).bind(display).bind(desc).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(
        json!({"ok":true,"result":Bot::from_row(row)?.public()}),
    ))
}
pub async fn action(
    State(app): State<App>,
    Extension(owner): Extension<Uuid>,
    Path((id, action)): Path<(String, String)>,
) -> Result<Response, Error> {
    let b = load(&app, owner, &id).await?;
    let result = match action.as_str() {
        "regenerate-token" => {
            let issued = tokens::issue(b.id, &app.encryption)?;
            sqlx::query(r#"UPDATE bots SET api_token=$2,api_token_hash=$3,"updatedAt"=now() WHERE id=$1 AND owner_user_id=$4"#).bind(b.id).bind(issued.encrypted).bind(issued.hash).bind(owner).execute(&app.db).await?;
            json!({"token":issued.raw})
        }
        "activate" => {
            sqlx::query(r#"UPDATE bots SET is_active=true,"updatedAt"=now() WHERE id=$1 AND owner_user_id=$2"#).bind(b.id).bind(owner).execute(&app.db).await?;
            json!(true)
        }
        "deactivate" => {
            let topics = app
                .broker
                .result("bot.get_user_topics", json!({"userId":b.user}))
                .await?;
            let mut failed = Vec::new();
            for topic in topics.as_array().ok_or_else(Error::internal)? {
                let r = app
                    .broker
                    .call(
                        "bot.remove_from_topic",
                        json!({"topicId":topic,"botUserId":b.user,"actorId":owner,"force":true}),
                        std::time::Duration::from_secs(10),
                    )
                    .await?;
                if r["ok"] != true {
                    failed.push(topic.as_str().unwrap_or_default())
                }
            }
            if !failed.is_empty() {
                return Err(Error::new(
                    502,
                    json!(format!(
                        "Не удалось удалить бота из топиков: {}",
                        failed.join(", ")
                    )),
                ));
            }
            app.broker
                .result("bot.delete_user", json!({"id":b.user}))
                .await
                .map_err(|e| {
                    Error::new(
                        502,
                        json!(format!(
                            "Не удалось удалить пользователя-бота из chat_server: {e}"
                        )),
                    )
                })?;
            sqlx::query("DELETE FROM bots WHERE id=$1 AND owner_user_id=$2")
                .bind(b.id)
                .bind(owner)
                .execute(&app.db)
                .await?;
            json!(true)
        }
        _ => return Err(Error::not_found()),
    };
    Ok((
        StatusCode::CREATED,
        Json(json!({"ok":true,"result":result})),
    )
        .into_response())
}

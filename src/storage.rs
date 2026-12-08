use crate::{App, Error};
use anyhow::{Context, Result};
use axum::{
    Json,
    extract::{Multipart, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use s3::{Bucket, BucketConfiguration, Region, creds::Credentials};
use serde_json::json;
use std::{env, sync::Arc};

pub async fn configure() -> Result<Option<Arc<Bucket>>> {
    if env::var("MINIO_DISABLED").as_deref() == Ok("true") {
        return Ok(None);
    }
    let secure = env::var("MINIO_USE_SSL").as_deref() == Ok("true");
    let port =
        env::var("MINIO_PORT").unwrap_or_else(|_| if secure { "443".into() } else { "80".into() });
    let port: u16 = port
        .rsplit(':')
        .next()
        .context("Missing S3 port")?
        .parse()?;
    let region = Region::Custom {
        region: "sep-1".into(),
        endpoint: format!(
            "{}://{}:{port}",
            if secure { "https" } else { "http" },
            env::var("MINIO_ENDPOINT")?
        ),
    };
    let credentials = Credentials::new(
        Some(&env::var("MINIO_ROOT_USER")?),
        Some(&env::var("MINIO_ROOT_PASSWORD")?),
        None,
        None,
        None,
    )?;
    let name = env::var("MINIO_BUCKET_NAME")?;
    let path_style = env::var("MINIO_PATH_STYLE").as_deref() == Ok("true");
    let mut bucket = Bucket::new(&name, region.clone(), credentials.clone())?;
    if path_style {
        bucket = bucket.with_path_style();
    }
    if !bucket.exists().await? {
        if path_style {
            Bucket::create_with_path_style(
                &name,
                region,
                credentials,
                BucketConfiguration::private(),
            )
            .await?;
        } else {
            Bucket::create(&name, region, credentials, BucketConfiguration::private()).await?;
        }
    }
    let policy = json!({"Version":"2012-10-17","Statement":[{"Effect":"Allow","Principal":{"AWS":["*"]},"Action":["s3:GetObject"],"Resource":[format!("arn:aws:s3:::{name}/*")]}]});
    bucket
        .put_bucket_policy(&serde_json::to_string(&policy)?)
        .await?;
    Ok(Some(Arc::from(bucket)))
}
pub async fn upload(State(app): State<App>, mut multipart: Multipart) -> Result<Response, Error> {
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| Error::internal())?
    {
        if field.name() != Some("document") {
            continue;
        }
        let name = field.file_name().ok_or_else(Error::internal)?;
        let suffix = name
            .rsplit('.')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("png");
        let id = format!("{}.{suffix}", uuid::Uuid::new_v4());
        let content_type = field
            .content_type()
            .unwrap_or("application/octet-stream")
            .to_owned();
        let data = field.bytes().await.map_err(|_| Error::internal())?;
        if let Some(bucket) = app.bucket {
            let hash = hex::encode(ring::digest::digest(&ring::digest::SHA256, &data));
            bucket
                .put_object_builder(&id, &data)
                .with_content_type(&content_type)
                .with_metadata("hash", &hash)
                .map_err(|_| Error::internal())?
                .execute()
                .await
                .map_err(|_| Error::internal())?;
        }
        return Ok((StatusCode::CREATED, Json(json!({"id":id}))).into_response());
    }
    Err(Error::internal())
}

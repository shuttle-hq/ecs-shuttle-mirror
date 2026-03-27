use std::time::Duration;

use anyhow::Context;
use http::HeaderValue;
use lambda_runtime::LambdaEvent;
use lambda_runtime::{tracing, Error};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use shuttle_api_client::ShuttleApiClient;
use tokio::io::AsyncReadExt;
use tower::{timeout::TimeoutLayer, ServiceBuilder};

use e2e::config::Config;
use e2e::e2e_deploy_build_delete_project;

/// Time out requests to the handler in 12 minutes.
const HANDLER_TIMEOUT: u64 = 720;

#[tokio::main]
async fn main() -> Result<(), Error> {
    tracing::init_default_subscriber();

    let timeout = TimeoutLayer::new(Duration::from_secs(HANDLER_TIMEOUT));

    let service = ServiceBuilder::new()
        .layer(timeout)
        .service_fn(e2e_canary_handler);

    lambda_runtime::run(service).await
}

/// There are more fields in the AWS SM response, but we don't care about them.
/// See https://docs.aws.amazon.com/secretsmanager/latest/apireference/API_GetSecretValue.html
#[derive(Deserialize)]
struct SecretResponse {
    #[serde(rename = "SecretString")]
    secret_string: String,
}

/// This is a made-up example of what a response structure may look like.
/// There is no restriction on what it can be. The runtime requires responses
/// to be serialized into json. The runtime pays no attention
/// to the contents of the response payload.
#[derive(Serialize)]
pub struct Response {
    req_id: String,
    msg: String,
}

/// We don't care about the fields in the request. If we are interested in some
/// fields from the cloudwatch trigger event, we can add them here.
#[derive(Deserialize)]
pub struct Request {}

// TODO: refactor to return Result<Response, Diagnostic> when this is released:
// https://github.com/awslabs/aws-lambda-rust-runtime/pull/907
pub async fn e2e_canary_handler(event: LambdaEvent<Request>) -> anyhow::Result<Response> {
    let config = Config::from_env()?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()?;

    let api_key = fetch_api_key(&client, &config).await?;

    tracing::info!("reading project archive file");
    let mut f = tokio::fs::File::open(&config.project_archive_path)
        .await
        .context("source code zip file not found")?;
    let metadata = tokio::fs::metadata(&config.project_archive_path)
        .await
        .context("unable to read source code zip file metadata")?;

    let mut buffer: Vec<u8> = Vec::with_capacity(metadata.len() as usize);

    f.read_to_end(&mut buffer)
        .await
        .context("unable to read source code zip file to the end")?;

    let client = ShuttleApiClient::new(config.ctl_api_endpoint, Some(api_key), None, None);

    e2e_deploy_build_delete_project(client, &config.project_name, buffer).await?;

    let resp = Response {
        req_id: event.context.request_id,
        msg: "E2E test run succeeded.".to_string(),
    };

    // Return `Response` (it will be serialized to JSON automatically by the runtime)
    Ok(resp)
}

/// Fetch the canary user API key using the AWS SM lambda extension.
/// See docs:
/// https://docs.aws.amazon.com/secretsmanager/latest/userguide/retrieving-secrets_lambda.html
pub async fn fetch_api_key(client: &reqwest::Client, config: &Config) -> anyhow::Result<String> {
    // Fetch user api key using the SM extension.
    Ok(client
        .get(
            format!(
                "http://localhost:{}/secretsmanager/get?secretId={}",
                config.secrets_extension_port, config.user_api_key_arn
            )
            .parse::<Url>()
            .context("failed to parse secrets extension address to url")?,
        )
        .header(
            "X-Aws-Parameters-Secrets-Token",
            HeaderValue::from_str(&config.aws_session_token)
                .context("failed to parse aws_session_token to header value")?,
        )
        .send()
        .await?
        .json::<SecretResponse>()
        .await?
        .secret_string)
}

use anyhow::Context;

pub struct Config {
    pub project_name: String,
    pub project_archive_path: String,
    pub aws_session_token: String,
    pub ctl_api_endpoint: String,
    pub user_api_key_arn: String,
    pub secrets_extension_port: String,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Config> {
        let project_name = std::env::var("CANARY_PROJECT_NAME")
            .context("CANARY_PROJECT_NAME env var should be set")?;
        let ctl_api_endpoint =
            std::env::var("CTL_API_ENDPOINT").context("CTL_API_ENDPOINT env var should be set")?;

        let project_archive_path = std::env::var("PROJECT_ARCHIVE_PATH")
            .context("PROJECT_ARCHIVE_PATH env var should be set")?;

        let user_api_key_arn =
            std::env::var("USER_API_KEY").context("USER_API_KEY env var should be set")?;

        let secrets_extension_port =
            std::env::var("PARAMETERS_SECRETS_EXTENSION_HTTP_PORT").unwrap_or("2773".to_string());

        let aws_session_token = std::env::var("AWS_SESSION_TOKEN")
            .context("AWS_SESSION_TOKEN should be set by lambda")?;

        Ok(Config {
            project_name,
            project_archive_path,
            aws_session_token,
            ctl_api_endpoint,
            user_api_key_arn,
            secrets_extension_port,
        })
    }
}

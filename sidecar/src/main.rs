use std::net::SocketAddr;
use std::process::exit;
use std::sync::Arc;

use clap::{arg, Parser};
use http::{uri::Parts, HeaderName, Uri};
use http_body_util::combinators::BoxBody;
use http_body_util::BodyExt;
use hyper::body::Bytes;
use hyper::header::HeaderValue;
use hyper::service::service_fn;
use hyper::{body, Request, Response};
use hyper_tls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use tokio::net::TcpListener;

// same as in shuttle-backends
pub static X_SHUTTLE_PROJECT_SECRET: HeaderName =
    HeaderName::from_static("x-shuttle-project-secret");

#[derive(Parser)]
struct Args {
    /// Where to open the HTTP proxy.
    #[arg(long, env, default_value_t = 8000)]
    pub proxy_port: u16,
    /// Where the Shuttle API can be reached in this environment.
    #[arg(long, env)]
    pub target_uri: Uri,
    /// The project secret we use to authenticate the proxied requests.
    #[arg(long, env)]
    pub project_secret: HeaderValue,
}

// We manually implement Debug to avoid logging sensitive values.
impl std::fmt::Debug for Args {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Args")
            .field("proxy_port", &self.proxy_port)
            .field("target_uri", &self.target_uri)
            .field("project_secret", &"[REDACTED]")
            .finish()
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    env_logger::init();

    let args = Args::parse();
    log::info!("starting sidecar with args: {args:?}");

    let addr = SocketAddr::from(([0, 0, 0, 0], args.proxy_port));
    let listener = TcpListener::bind(addr).await?;

    let args = Arc::new(args);
    loop {
        let (stream, _) = listener.accept().await?;
        let io = TokioIo::new(stream);

        let args = Arc::clone(&args);
        tokio::task::spawn(async move {
            if let Err(err) = auto::Builder::new(TokioExecutor::new())
                .serve_connection(io, service_fn(|req| proxy_handler(Arc::clone(&args), req)))
                .await
            {
                eprintln!("Error serving connection: {err:?}");
            }
        });
    }
}

async fn proxy_handler(
    args: Arc<Args>,
    mut req: Request<body::Incoming>,
) -> Result<Response<BoxBody<Bytes, hyper::Error>>, hyper::Error> {
    let req_method = req.method().clone();
    let req_uri = req.uri().clone();
    log::info!("Proxying {req_method} {req_uri}");

    // Shut down if this special endpoint is called
    if req_uri
        .path_and_query()
        .map(|pq| pq.path())
        .is_some_and(|p| p == "/__shuttle/shutdown")
    {
        log::info!("Received shutdown call");
        exit(0);
    }

    // modify uri
    let mut parts = Parts::default();
    parts.scheme = args.target_uri.scheme().cloned();
    parts.authority = args.target_uri.authority().cloned();
    parts.path_and_query = req_uri.path_and_query().cloned();
    let new_uri = Uri::from_parts(parts).unwrap();
    *req.uri_mut() = new_uri;

    // insert header
    req.headers_mut().insert(
        X_SHUTTLE_PROJECT_SECRET.clone(),
        args.project_secret.clone(),
    );

    // forward request
    let https = HttpsConnector::new();
    let client =
        Client::builder(TokioExecutor::new()).build::<_, BoxBody<Bytes, hyper::Error>>(https);
    let res = client.request(req.map(|b| b.boxed())).await.unwrap();
    let status = res.status();
    log::info!("Response from {req_method} {req_uri} : {status}");

    Ok(res.map(|b| b.boxed()))
}

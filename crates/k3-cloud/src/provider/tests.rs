use super::*;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use ureq::{Body, SendBody, http::Response, middleware::MiddlewareNext};

fn bucket(name: &str, readonly: bool, path_style: bool) -> Bucket {
    let p = Profile::parse(
        &json!({"name":"Test","provider":name,"bucket":"songs","prefix":"k3/",
        "region":"cn-hangzhou","endpoint":"https://storage.example.invalid",
        "path_style":path_style,"readonly":readonly}),
    )
    .unwrap();
    Bucket::new(p, ["demo-id".to_owned(), "demo-secret".to_owned()]).unwrap()
}

#[test]
fn hangzhou_list_signs_the_region_without_the_endpoint_prefix() -> Result<()> {
    let mut profile = bucket("oss", false, false).profile;
    profile.endpoint = "https://oss-cn-hangzhou.aliyuncs.com".into();
    let store = Bucket::new(profile, ["demo-id".into(), "demo-secret".into()])?;
    let req = store.request(
        "GET",
        "",
        &[("list-type", "2"), ("prefix", "k3/projects/")],
        &[],
    )?;
    assert_eq!(req.uri().host(), Some("songs.oss-cn-hangzhou.aliyuncs.com"));
    let auth = req.headers()["authorization"].to_str().unwrap();
    assert!(auth.contains("/cn-hangzhou/oss/aliyun_v4_request,"));
    assert!(auth.contains("AdditionalHeaders=host,"));
    assert_eq!(req.headers()["host"], "songs.oss-cn-hangzhou.aliyuncs.com");
    Ok(())
}

#[test]
fn writable_connection_test_signs_probe_and_cleans_up() -> Result<()> {
    for (provider, scheme, header, value, path_style) in [
        (
            "oss",
            "OSS4-HMAC-SHA256",
            "x-oss-forbid-overwrite",
            "true",
            false,
        ),
        ("s3", "AWS4-HMAC-SHA256", "if-none-match", "*", false),
        ("s3", "AWS4-HMAC-SHA256", "if-none-match", "*", true),
    ] {
        let mut store = bucket(provider, false, path_style);
        let count = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&count);
        store.agent = ureq::Agent::config_builder()
            .middleware(move |req: Request<SendBody>, _: MiddlewareNext| {
                let step = seen.fetch_add(1, Ordering::SeqCst);
                assert_eq!(
                    req.method().as_str(),
                    ["GET", "PUT", "GET", "PUT", "DELETE"][step]
                );
                let uri = req.uri();
                assert_eq!(uri.scheme_str(), Some("https"));
                assert_eq!(
                    uri.host(),
                    Some(if path_style {
                        "storage.example.invalid"
                    } else {
                        "songs.storage.example.invalid"
                    })
                );
                let auth = req.headers()["authorization"].to_str().unwrap();
                if provider == "oss" {
                    assert!(auth.contains("AdditionalHeaders=host,"));
                    assert_eq!(req.headers()["host"], uri.authority().unwrap().as_str());
                }
                assert!(
                    auth.starts_with(scheme)
                        && auth.contains("demo-id/")
                        && !auth.contains("demo-secret")
                );
                if step == 0 {
                    let url = Url::parse(&uri.to_string()).unwrap();
                    assert!(
                        url.query_pairs()
                            .any(|(k, v)| k == "prefix" && v == "k3/projects/")
                    );
                } else {
                    assert!(uri.path().starts_with(if path_style {
                        "/songs/k3/probe/"
                    } else {
                        "/k3/probe/"
                    }));
                }
                if req.method() == "PUT" {
                    assert_eq!(req.headers()[header], value);
                }
                let (status, data) = match step {
                    0 => (
                        200,
                        "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>",
                    ),
                    2 => (200, "K3"),
                    3 => (if provider == "oss" { 409 } else { 412 }, ""),
                    _ => (200, ""),
                };
                Ok(Response::builder()
                    .status(status)
                    .body(Body::builder().data(data))
                    .unwrap())
            })
            .build()
            .into();
        store.test()?;
        assert_eq!(count.load(Ordering::SeqCst), 5);
    }
    Ok(())
}
#[test]
fn handshake_and_connection_errors_are_distinct() {
    use std::io::{Error as IoError, ErrorKind};
    let tls = rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer);
    let error = ureq::Error::Io(IoError::new(ErrorKind::InvalidData, tls));
    assert_eq!(
        network("ListObjectsV2", &error).to_string(),
        format!("{TLS}\nListObjectsV2 · InvalidCertificate")
    );
    let error = ureq::Error::Io(IoError::new(ErrorKind::ConnectionRefused, "private"));
    assert_eq!(
        network("GetObject", &error).to_string(),
        format!("{NETWORK}\nGetObject · ConnectionRefused")
    );
}

#[test]
fn failed_probe_displays_only_safe_identifiers() {
    for provider in ["s3", "oss"] {
        let mut store = bucket(provider, false, false);
        store.agent = ureq::Agent::config_builder()
            .middleware(|_: Request<SendBody>, _: MiddlewareNext| {
                let error = concat!(
                    "<Error><Code>AccessDenied</Code>",
                    "<Message>demo-id demo-secret signed-url</Message>",
                    "<RequestId>REQ123</RequestId><EC>0003-00000001</EC></Error>"
                );
                Ok(Response::builder()
                    .status(403)
                    .body(Body::builder().data(error))
                    .unwrap())
            })
            .build()
            .into();
        let detail = store.test().unwrap_err().to_string();
        assert_eq!(
            detail,
            format!(
                "{PERMISSIONS}\nListObjectsV2 · HTTP 403 · AccessDenied · EC 0003-00000001 · Request ID REQ123"
            )
        );
        let err = service_error(
            "PutObject",
            403,
            &HeaderMap::new(),
            b"<Error><Code>SignatureDoesNotMatch</Code><RequestId>demo-secret</RequestId></Error>",
            &store.keys,
        );
        assert_eq!(
            err.to_string(),
            format!("{SIGNATURE}\nPutObject · HTTP 403 · SignatureDoesNotMatch")
        );
    }
}
#[test]
fn readonly_lists_pages_and_denies_writes() -> Result<()> {
    let mut store = bucket("oss", true, false);
    store.agent = ureq::Agent::config_builder()
        .middleware(|req: Request<SendBody>, _: MiddlewareNext| {
            assert_eq!(req.method(), "GET");
            let url = Url::parse(&req.uri().to_string()).unwrap();
            let token = url.query_pairs().find(|(k, _)| k == "continuation-token");
            let body = if let Some((_, value)) = token {
                assert_eq!(value, "a+/=");
                concat!(
                    "<ListBucketResult><IsTruncated>false</IsTruncated>",
                    "<Contents><Key>k3/projects/sample</Key></Contents></ListBucketResult>"
                )
            } else {
                concat!(
                    "<ListBucketResult><IsTruncated>true</IsTruncated>",
                    "<NextContinuationToken>a+/=</NextContinuationToken></ListBucketResult>"
                )
            };
            Ok(Response::new(Body::builder().data(body)))
        })
        .build()
        .into();
    assert_eq!(store.list("projects/")?, ["projects/sample"]);
    assert!(store.create("project", b"bad").is_err());
    assert!(store.delete("project").is_err());
    for key in [
        "projects/../../outside",
        "projects/%2e%2e/outside",
        "projects/..\\outside",
    ] {
        assert!(store.request("GET", key, &[], &[]).is_err());
    }
    Ok(())
}

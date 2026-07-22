use ossproxy_core::{Backend, BackendError};

#[test]
fn accepts_only_bare_backend_origins_and_safe_signing_regions() {
    let backend = Backend::new(
        "https://s3.example.test:9443/"
            .parse()
            .expect("valid origin URI"),
        "us-east-1",
    )
    .expect("bare HTTPS origin is accepted");
    assert_eq!(backend.region(), "us-east-1");

    for endpoint in [
        "https://s3.example.test/base",
        "https://s3.example.test/?tenant=one",
        "https://user:secret@s3.example.test/",
    ] {
        let error = Backend::new(endpoint.parse().expect("syntactically valid URI"), "auto")
            .expect_err("unsafe or ambiguous backend endpoint must be rejected");
        assert!(matches!(error, BackendError::InvalidEndpoint));
    }

    let error = Backend::new(
        "https://s3.example.test/"
            .parse()
            .expect("valid origin URI"),
        "us east 1",
    )
    .expect_err("region whitespace must not enter an Authorization header");
    assert!(matches!(error, BackendError::InvalidRegion));
}

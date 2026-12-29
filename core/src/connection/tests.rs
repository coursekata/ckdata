use super::*;
use aws_config::ConfigLoader;
use aws_config::retry::RetryConfig;
use aws_credential_types::{Credentials, provider};
use aws_smithy_async::time::StaticTimeSource;
use aws_smithy_http_client::test_util::{NeverClient, ReplayEvent, StaticReplayClient};
use aws_smithy_types::body::SdkBody;
use aws_types::os_shim_internal::{Env, Fs};
use std::time::Duration;

const EPOCH: u64 = 1_704_067_200;
const ROLE: &str = "arn:aws:iam::000000000000:role/synthetic-reader";

fn options() -> ConnectionOptions {
    ConnectionOptions::new("synthetic-workgroup", "synthetic_schema")
}

fn loader(extra: &[(&str, &str)]) -> ConfigLoader {
    let mut env = vec![
        ("AWS_CONFIG_FILE", "/synthetic/config"),
        ("AWS_SHARED_CREDENTIALS_FILE", "/synthetic/credentials"),
        ("AWS_EC2_METADATA_DISABLED", "true"),
    ];
    env.extend_from_slice(extra);
    aws_config::defaults(BehaviorVersion::latest())
        .env(Env::from_slice(&env))
        .fs(Fs::from_slice(&[
            ("/synthetic/config", "[profile analyst]\nregion = eu-west-1\n[default]\nregion = us-west-2\n"),
            ("/synthetic/credentials", "[analyst]\naws_access_key_id = PROFILE_KEY\naws_secret_access_key = synthetic-profile-secret\n"),
        ]))
        .http_client(NeverClient::new())
}

#[tokio::test]
async fn profile_environment_selects_the_profile_without_an_explicit_override() {
    let connection = with_loader(options(), loader(&[("AWS_PROFILE", "analyst")]))
        .await
        .unwrap();
    assert_eq!(connection.region(), "eu-west-1");
    let credentials = connection
        .config
        .credentials_provider()
        .unwrap()
        .provide_credentials()
        .await
        .unwrap();
    assert_eq!(credentials.access_key_id(), "PROFILE_KEY");
}

#[tokio::test]
async fn missing_credentials_and_invalid_settings_fail_without_network_or_real_files() {
    let error = with_loader(options(), loader(&[])).await.unwrap_err();
    assert!(matches!(error, Error::CredentialsUnavailable { .. }));
    for opts in [
        ConnectionOptions::new("", "schema"),
        ConnectionOptions::new("workgroup", ""),
        ConnectionOptions {
            role_arn: Some("arn:aws:iam::000000000000:user/not-a-role".into()),
            ..options()
        },
        ConnectionOptions {
            output_location: Some("https://invalid.example/results/".into()),
            ..options()
        },
    ] {
        assert!(matches!(
            with_loader(opts, loader(&[])).await,
            Err(Error::InvalidSetting(_))
        ));
    }
}

#[tokio::test(start_paused = true)]
async fn standard_connections_retain_their_refreshing_source_provider() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[derive(Debug)]
    struct Rotating(Arc<AtomicUsize>);
    impl ProvideCredentials for Rotating {
        fn provide_credentials<'a>(&'a self) -> provider::future::ProvideCredentials<'a>
        where
            Self: 'a,
        {
            let generation = self.0.fetch_add(1, Ordering::SeqCst);
            provider::future::ProvideCredentials::ready(Ok(Credentials::new(
                format!("SOURCE_{generation}"),
                "synthetic-secret",
                None,
                None,
                "synthetic-refresh",
            )))
        }
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let config = SdkConfig::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new("us-west-2"))
        .credentials_provider(SharedCredentialsProvider::new(Rotating(calls.clone())))
        .http_client(NeverClient::new())
        .build();
    let connection = Connection::from_config(options(), config).await.unwrap();
    tokio::time::advance(Duration::from_secs(7200)).await;
    let refreshed = connection
        .config
        .credentials_provider()
        .unwrap()
        .provide_credentials()
        .await
        .unwrap();
    assert_eq!(refreshed.access_key_id(), "SOURCE_1");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn no_region_fails_before_any_service_request() {
    let config = SdkConfig::builder()
        .behavior_version(BehaviorVersion::latest())
        .credentials_provider(SharedCredentialsProvider::new(Credentials::new(
            "SYNTHETIC",
            "synthetic-secret",
            None,
            None,
            "test",
        )))
        .http_client(NeverClient::new())
        .build();
    assert!(matches!(
        Connection::from_config(options(), config).await,
        Err(Error::MissingRegion)
    ));
}

fn response(expiration: &str) -> String {
    format!(
        r#"<AssumeRoleResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/">
      <AssumeRoleResult><Credentials>
        <AccessKeyId>ASSUMED_KEY</AccessKeyId>
        <SecretAccessKey>synthetic-role-secret</SecretAccessKey>
        <SessionToken>synthetic-role-token</SessionToken>
        <Expiration>{expiration}</Expiration>
      </Credentials></AssumeRoleResult>
      <ResponseMetadata><RequestId>synthetic-request</RequestId></ResponseMetadata>
    </AssumeRoleResponse>"#
    )
}

fn config(http: StaticReplayClient) -> SdkConfig {
    SdkConfig::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new("us-west-2"))
        .credentials_provider(SharedCredentialsProvider::new(Credentials::new(
            "SOURCE_KEY",
            "synthetic-source-secret",
            None,
            None,
            "synthetic",
        )))
        .time_source(StaticTimeSource::from_secs(EPOCH))
        .retry_config(RetryConfig::standard().with_max_attempts(1))
        .http_client(http)
        .build()
}

fn replay(status: u16, body: String) -> StaticReplayClient {
    StaticReplayClient::new(vec![ReplayEvent::new(
        http::Request::new(SdkBody::empty()),
        http::Response::builder()
            .status(status)
            .header("content-type", "text/xml")
            .body(SdkBody::from(body))
            .unwrap(),
    )])
}

#[tokio::test]
async fn custom_sdk_configuration_has_explicit_profile_and_region_semantics() {
    let config = config(StaticReplayClient::new(vec![]));
    let mut opts = options();
    opts.region = Some("eu-central-1".into());
    let connection = Connection::connect_with_config(opts, config.clone())
        .await
        .unwrap();
    assert_eq!(connection.region(), "eu-central-1");
    let mut opts = options();
    opts.profile = Some("unresolved-profile".into());
    assert!(matches!(
        Connection::connect_with_config(opts, config).await,
        Err(Error::InvalidSetting(_))
    ));
}

#[tokio::test]
async fn identity_check_retains_the_sdk_user_id_without_a_data_query() {
    let http = replay(200, r#"<GetCallerIdentityResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/"><GetCallerIdentityResult><Account>000000000000</Account><Arn>arn:aws:sts::000000000000:assumed-role/synthetic/session</Arn><UserId>synthetic</UserId></GetCallerIdentityResult></GetCallerIdentityResponse>"#.into());
    let connection = Connection::from_config(options(), config(http.clone()))
        .await
        .unwrap();
    let identity = connection.caller_identity().await.unwrap();
    assert_eq!(identity.user_id(), Some("synthetic"));
    assert_eq!(identity.account(), Some("000000000000"));
    assert!(identity.arn().unwrap().ends_with("/synthetic/session"));
    let requests: Vec<_> = http
        .actual_requests()
        .map(|request| String::from_utf8(request.body().bytes().unwrap().to_vec()).unwrap())
        .collect();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].contains("Action=GetCallerIdentity"));
}

#[tokio::test]
async fn denied_or_already_expired_role_response_never_becomes_a_connection() {
    let http = replay(403, r#"<ErrorResponse><Error><Type>Sender</Type><Code>AccessDenied</Code><Message>check the role trust policy</Message></Error><RequestId>synthetic</RequestId></ErrorResponse>"#.into());
    let opts = ConnectionOptions {
        role_arn: Some(ROLE.into()),
        ..options()
    };
    let error = Connection::from_config(opts.clone(), config(http))
        .await
        .unwrap_err();
    assert!(matches!(&error, Error::AssumeRole { code, .. } if code == "AccessDenied"));
    assert!(error.to_string().contains("check the role trust policy"));
    let http = replay(200, response("2023-12-31T23:59:00Z"));
    assert!(matches!(
        Connection::from_config(opts, config(http)).await,
        Err(Error::InvalidRoleCredentials)
    ));
}

#[tokio::test]
async fn role_signature_failure_does_not_expose_signed_authentication_details() {
    let http = replay(403, r#"<ErrorResponse><Error><Type>Sender</Type><Code>SignatureDoesNotMatch</Code><Message>synthetic signed authentication detail</Message></Error><RequestId>synthetic</RequestId></ErrorResponse>"#.into());
    let result = Connection::from_config(
        ConnectionOptions {
            role_arn: Some(ROLE.into()),
            ..options()
        },
        config(http),
    )
    .await;
    let error = result.unwrap_err();
    let reply = error.request_failure().unwrap();
    assert!(
        reply
            .sdk::<aws_credential_types::provider::error::CredentialsError>()
            .is_some()
    );
    let data = reply.binding_data().unwrap();
    let detail = data.as_object().unwrap()["Error"].as_object().unwrap();
    assert!(detail.contains_key("Code"));
    assert!(!detail.contains_key("Message"));
    assert!(
        matches!(&error, Error::AssumeRole { code, message: None, .. } if code == "SignatureDoesNotMatch")
    );
    assert!(!format!("{error:?} {error}").contains("synthetic signed authentication detail"));
}

#[test]
fn role_validation_accepts_other_accounts_and_partitions_but_rejects_wildcards() {
    for arn in [
        "arn:aws:iam::111111111111:role/team/reader",
        "arn:aws-us-gov:iam::222222222222:role/reader",
    ] {
        ConnectionOptions {
            role_arn: Some(arn.into()),
            ..options()
        }
        .validate()
        .unwrap();
    }
    for arn in [
        "arn:aws:iam::000000000000:role/*",
        "arn:aws:sts::000000000000:assumed-role/reader/session",
        "",
    ] {
        assert!(
            ConnectionOptions {
                role_arn: Some(arn.into()),
                ..options()
            }
            .validate()
            .is_err()
        );
    }
}

fn json_replay(responses: &[(u16, &str)]) -> StaticReplayClient {
    StaticReplayClient::new(
        responses
            .iter()
            .map(|(status, body)| {
                ReplayEvent::new(
                    http::Request::new(SdkBody::empty()),
                    http::Response::builder()
                        .status(*status)
                        .header("content-type", "application/json")
                        .body(SdkBody::from(*body))
                        .unwrap(),
                )
            })
            .collect(),
    )
}

#[tokio::test]
async fn catalog_discovery_preserves_types_and_paginates_without_submitting_queries() {
    let http = json_replay(&[
        (
            200,
            r#"{"TableMetadata":{"Name":"types","Parameters":{"retained":"yes"},"TableType":"EXTERNAL_TABLE","Columns":[{"Name":"big","Type":"bigint","Comment":"invented"},{"Name":"future_type"}],"PartitionKeys":[{"Name":"day","Type":"date"}]}}"#,
        ),
        (
            200,
            r#"{"TableMetadataList":[{"Name":"types"}],"NextToken":"synthetic-next"}"#,
        ),
        (200, r#"{"TableMetadataList":[{"Name":"other"}]}"#),
    ]);
    let connection = Connection::from_config(options(), config(http.clone()))
        .await
        .unwrap();
    let response = connection.table_metadata_response("types").await.unwrap();
    let table = response.table_metadata().unwrap();
    assert_eq!(table.parameters().unwrap()["retained"], "yes");
    assert_eq!(table.columns()[0].r#type.as_deref(), Some("bigint"));
    assert_eq!(table.columns()[0].comment.as_deref(), Some("invented"));
    assert_eq!(
        table.columns()[1].r#type,
        None,
        "missing metadata must not invent a type"
    );
    assert_eq!(table.partition_keys()[0].name, "day");
    let first = connection.table_page(None).await.unwrap();
    let second = connection
        .table_page(first.next_token.as_deref())
        .await
        .unwrap();
    assert_eq!(first.table_metadata_list()[0].name, "types");
    assert_eq!(second.table_metadata_list()[0].name, "other");
    assert_eq!(second.next_token, None);
    let uris: Vec<_> = http
        .actual_requests()
        .map(|request| {
            assert_eq!(request.method(), "GET");
            request.uri().parse::<http::Uri>().unwrap()
        })
        .collect();
    let tables = "/data-catalogs/AwsDataCatalog/databases/synthetic_schema/tables";
    assert_eq!(uris.len(), 3);
    assert_eq!(uris[0].path(), format!("{tables}/types"));
    for uri in &uris {
        assert!(
            uri.query()
                .unwrap()
                .split('&')
                .any(|p| p == "WorkGroup=synthetic-workgroup")
        );
    }
    for (uri, expected_token) in uris[1..].iter().zip([None, Some("synthetic-next")]) {
        assert_eq!(uri.path(), tables);
        let mut params = uri.query().unwrap().split('&');
        assert!(params.clone().any(|p| p == "MaxResults=50"));
        assert_eq!(
            params.find_map(|p| p.strip_prefix("NextToken=")),
            expected_token
        );
    }
}

#[tokio::test]
async fn object_metadata_uses_the_connection_and_preserves_a_bodyless_denial() {
    let http = StaticReplayClient::new(
        [200, 403]
            .into_iter()
            .map(|status| {
                ReplayEvent::new(
                    http::Request::new(SdkBody::empty()),
                    http::Response::builder()
                        .status(status)
                        .header("x-amz-request-id", "synthetic")
                        .header("x-amz-version-id", "marker-version")
                        .body(SdkBody::empty())
                        .unwrap(),
                )
            })
            .collect(),
    );
    let connection = Connection::from_config(options(), config(http.clone()))
        .await
        .unwrap();
    for invalid in ["s3://bucket/", "s3://bucket/../key", "https://bucket/key"] {
        assert!(matches!(
            connection.head_object(invalid).await,
            Err(Error::InvalidSetting(_))
        ));
    }
    let result = connection
        .head_object("s3://bucket/allowed/marker")
        .await
        .unwrap();
    assert_eq!(result.version_id(), Some("marker-version"));
    let error = connection
        .head_object("s3://bucket/private/marker")
        .await
        .unwrap_err();
    let response = error.binding_response().unwrap().unwrap();
    let fields = response.as_object().unwrap();
    assert_eq!(fields["SdkError"].as_string(), Some("ServiceError"));
    assert!(!fields["Error"].as_object().unwrap().contains_key("Code"));
    let metadata = fields["ResponseMetadata"].as_object().unwrap();
    assert_eq!(metadata["HTTPStatusCode"], 403_i32.into());
    assert_eq!(metadata["RequestId"].as_string(), Some("synthetic"));
    let paths: Vec<_> = http
        .actual_requests()
        .map(|req| {
            assert_eq!(req.method(), "HEAD");
            req.uri().parse::<http::Uri>().unwrap().path().to_owned()
        })
        .collect();
    assert_eq!(paths, ["/allowed/marker", "/private/marker"]);
}

#[tokio::test]
async fn catalog_failure_retains_code_and_modeled_guidance() {
    let http = json_replay(&[(
        400,
        r#"{"__type":"AccessDeniedException","Message":"check the catalog permission"}"#,
    )]);
    let connection = Connection::from_config(options(), config(http))
        .await
        .unwrap();
    let error = connection.table_metadata("types").await.unwrap_err();
    assert!(
        matches!(&error, Error::Service { operation: "GetTableMetadata", code, .. } if code == "AccessDeniedException")
    );
    assert!(error.to_string().contains("check the catalog permission"));
    let http = json_replay(&[(200, "{}")]);
    let connection = Connection::from_config(options(), config(http))
        .await
        .unwrap();
    assert!(matches!(
        connection.table_metadata("types").await,
        Err(Error::InvalidServiceResponse("GetTableMetadata"))
    ));
}

async fn with_loader(
    opts: ConnectionOptions,
    mut loader: ConfigLoader,
) -> Result<Connection, Error> {
    opts.validate()?;
    if let Some(region) = &opts.region {
        loader = loader.region(Region::new(region.clone()));
    }
    Connection::from_config(opts, loader.load().await).await
}

#[tokio::test]
async fn required_roles_renew_with_the_same_target_and_never_fall_back_to_source() {
    let http = StaticReplayClient::new(
        [
            (200, response("2024-01-01T01:00:00Z")),
            (
                200,
                response("2024-01-01T02:00:00Z").replace("ASSUMED_KEY", "RENEWED_KEY"),
            ),
            (
                403,
                r#"<ErrorResponse><Error><Code>AccessDenied</Code></Error></ErrorResponse>"#
                    .to_owned(),
            ),
        ]
        .into_iter()
        .map(|(status, body)| {
            ReplayEvent::new(
                http::Request::new(SdkBody::empty()),
                http::Response::builder()
                    .status(status)
                    .header("content-type", "text/xml")
                    .body(SdkBody::from(body))
                    .unwrap(),
            )
        })
        .collect(),
    );
    let connection = Connection::from_config(
        ConnectionOptions {
            role_arn: Some(ROLE.into()),
            ..options()
        },
        config(http.clone()),
    )
    .await
    .unwrap();
    let selected = connection.with_schema("another_schema").unwrap();
    let provider = selected.config.credentials_provider().unwrap();
    assert_eq!(
        provider
            .provide_credentials()
            .await
            .unwrap()
            .access_key_id(),
        "RENEWED_KEY"
    );
    assert!(provider.provide_credentials().await.is_err());
    let requests: Vec<_> = http
        .actual_requests()
        .map(|request| String::from_utf8_lossy(request.body().bytes().unwrap()).into_owned())
        .collect();
    assert_eq!(requests.len(), 3);
    for request in requests {
        assert!(
            request.contains("RoleArn=arn%3Aaws%3Aiam%3A%3A000000000000%3Arole%2Fsynthetic-reader")
        );
        assert!(request.contains("RoleSessionName=ckdata-connection"));
    }
    assert!(!format!("{connection:?}").contains("synthetic-role-secret"));
}

#[derive(Clone, Debug)]
struct Clock(std::sync::Arc<std::sync::atomic::AtomicU64>);
impl aws_smithy_async::time::TimeSource for Clock {
    fn now(&self) -> std::time::SystemTime {
        std::time::UNIX_EPOCH
            + Duration::from_secs(self.0.load(std::sync::atomic::Ordering::SeqCst))
    }
}

#[tokio::test(start_paused = true)]
async fn sdk_clients_share_role_credentials_and_renew_after_expiry_without_source_fallback() {
    use aws_smithy_http_client::test_util::infallible_client_fn;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    };
    let now = Arc::new(AtomicU64::new(EPOCH));
    let assumptions = Arc::new(AtomicUsize::new(0));
    let reads = Arc::new(AtomicUsize::new(0));
    let deny = Arc::new(AtomicBool::new(false));
    let (clock, assumed, seen, denied) = (
        now.clone(),
        assumptions.clone(),
        reads.clone(),
        deny.clone(),
    );
    let http = infallible_client_fn(move |request| {
        let body = String::from_utf8_lossy(request.body().bytes().unwrap());
        let (status, kind, response) = if body.contains("Action=AssumeRole") {
            let generation = assumed.fetch_add(1, Ordering::SeqCst) + 1;
            assert!(
                body.contains(
                    "RoleArn=arn%3Aaws%3Aiam%3A%3A000000000000%3Arole%2Fsynthetic-reader"
                )
            );
            if denied.load(Ordering::SeqCst) {
                (
                    403,
                    "text/xml",
                    "<ErrorResponse><Error><Code>AccessDenied</Code></Error></ErrorResponse>"
                        .into(),
                )
            } else {
                let expires = if clock.load(Ordering::SeqCst) == EPOCH {
                    "2024-01-01T01:00:00Z"
                } else {
                    "2024-01-01T03:00:00Z"
                };
                (
                    200,
                    "text/xml",
                    response(expires).replace("ASSUMED_KEY", &format!("TARGET_{generation}")),
                )
            }
        } else {
            seen.fetch_add(1, Ordering::SeqCst);
            assert!(
                request.headers()["authorization"]
                    .to_str()
                    .unwrap()
                    .contains("TARGET_")
            );
            (
                200,
                "application/json",
                r#"{"WorkGroup":{"Name":"synthetic","State":"ENABLED","Configuration":{}}}"#.into(),
            )
        };
        http::Response::builder()
            .status(status)
            .header("content-type", kind)
            .body(response)
            .unwrap()
    });
    let config = config(StaticReplayClient::new(vec![]))
        .to_builder()
        .time_source(Clock(now.clone()))
        .http_client(http)
        .build();
    let connection = Connection::from_config(
        ConnectionOptions {
            role_arn: Some(ROLE.into()),
            ..options()
        },
        config,
    )
    .await
    .unwrap();
    connection.workgroup_configuration().await.unwrap();
    let initial_assumptions = assumptions.load(Ordering::SeqCst);
    connection.workgroup_configuration().await.unwrap();
    assert_eq!(
        assumptions.load(Ordering::SeqCst),
        initial_assumptions,
        "clients share the SDK identity cache"
    );
    now.store(EPOCH + 3601, Ordering::SeqCst);
    tokio::time::advance(Duration::from_secs(3601)).await;
    connection.workgroup_configuration().await.unwrap();
    assert_eq!(assumptions.load(Ordering::SeqCst), initial_assumptions + 1);
    deny.store(true, Ordering::SeqCst);
    now.store(EPOCH + 10801, Ordering::SeqCst);
    tokio::time::advance(Duration::from_secs(7200)).await;
    assert!(connection.workgroup_configuration().await.is_err());
    assert_eq!(
        reads.load(Ordering::SeqCst),
        3,
        "failed renewal sends no request with source credentials"
    );
}

#[test]
fn runtime_role_identity_must_agree_with_the_configured_target_without_guessing_iam_paths() {
    let role = "arn:aws:iam::111122223333:role/team/Reader";
    let identity = CallerIdentity::builder()
        .account("111122223333")
        .arn("arn:aws:sts::111122223333:assumed-role/Reader/session")
        .build();
    validate_role_identity(&identity, role).unwrap();
    for arn in [
        "arn:aws:sts::111122223333:assumed-role/Other/session",
        "arn:aws:sts::444455556666:assumed-role/Reader/session",
        "arn:aws-cn:sts::111122223333:assumed-role/Reader/session",
        "arn:aws:iam::111122223333:user/Reader",
    ] {
        assert!(matches!(
            validate_role_identity(
                &CallerIdentity::builder()
                    .set_account(identity.account.clone())
                    .arn(arn)
                    .build(),
                role
            ),
            Err(Error::RoleIdentityMismatch { .. })
        ));
    }
}

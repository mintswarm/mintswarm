//! The fact feed on the API listener of `serve`, with `--features pg-tests`: `FactsService`'s
//! `ListFacts` over the facts table, end to end over gRPC and HTTP JSON.
//!
//! Each test sets up its own world: a migrated test database, facts appended with
//! [`PgFacts::append`] from the journal fixture under `tests/fixtures/journal/`, each fixture
//! fact encoded once per distinct writer so that every request is a new row, and the API
//! listener hosted with `serve::host` over the services `api_services` builds. Records are
//! compared as their protobuf bytes, through `otlp::export_of` and `otlp::to_bytes`, so the
//! tests name no OTLP type.
//!
//! - No cursor gives the oldest rows first, each as the record stored; the limit defaults to 50
//!   and is capped at 200.
//! - A consumer paging while rows are appended, then resuming from its last `next` after more
//!   are, receives every row exactly once, in feed order.
//! - A malformed cursor and a negative limit are `INVALID_ARGUMENT`, and a cursor after the last
//!   row gives an empty page carrying that cursor.
//! - `GET /v1/facts` answers what gRPC answers, and `/openapi.json` lists the route.
//! - `GetReport` is `UNIMPLEMENTED`, `501` over HTTP JSON.
//! - With a login provider served, both RPCs need a session.

#[cfg(feature = "pg-tests")]
mod pg {
    use std::collections::{BTreeMap, HashSet};
    use std::net::SocketAddr;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use mintswarm_config::{ProviderKind, ProviderSettings, Trust};
    use mintswarm_core::facts::{PgFacts, StoredFact};
    use mintswarm_core::intake::KeeperFilers;
    use mintswarm_core::migrations;
    use mintswarm_core::plane;
    use mintswarm_core::projects::ProjectRoutes;
    use mintswarm_core::queue::PgJobQueue;
    use mintswarm_core::testing::pg::{self, TestDatabase};
    use mintswarm_core::watch::{
        MemoryWatchLog, ProjectAdmission, ProjectSenders, Retention, Senders,
    };
    use mintswarm_domain::auth::SessionLimits;
    use mintswarm_domain::facts::Fact;
    use mintswarm_domain::hosting::GitHost;
    use mintswarm_domain::ids::ProviderId;
    use mintswarm_github::RetryPolicy;
    use mintswarm_proto::facts::v1::facts_service_client::FactsServiceClient;
    use mintswarm_proto::facts::v1::{
        FactsReportFormat, FactsReportGrouping, GetReportRequest, ListFactsRequest,
        ListFactsResponse,
    };
    use mintswarm_proto::otlp::{self, Origin};
    use mintswarm_server::serve::{ApiListener, api_services, host};
    use mintswarm_server::webhooks::{Limits, Receiver, Secret, bind};
    use prost_reflect::DynamicMessage;
    use tokio::task::JoinHandle;
    use tonic::Code;
    use tonic::transport::Channel;
    use uuid::Uuid;

    /// The bound on every wait.
    const DEADLINE: Duration = Duration::from_secs(20);

    /// A migrated test database.
    async fn database() -> TestDatabase {
        let (db, _) = pg::migrated_database(migrations::embedded())
            .await
            .expect("the test database is migrated");
        db
    }

    /// A job queue on `db`, whose schema is ready.
    async fn queue_on(db: &TestDatabase) -> PgJobQueue {
        plane::open_job_queue(db.config(), Duration::from_millis(50), |_| {})
            .expect("the pool settings are valid")
            .await
    }

    /// The facts table on `db`.
    fn store(db: &TestDatabase) -> PgFacts {
        PgFacts::new(plane::open_pool(db.config()).expect("a pool"))
    }

    /// The facts of the journal fixture's distinct lines that decode, in file order.
    fn fixture_facts() -> Vec<Fact> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/journal");
        let mut facts = Vec::new();
        let mut seen = HashSet::new();
        for name in ["2026-11-21.jsonl", "2026-11-22.jsonl"] {
            let text = std::fs::read_to_string(dir.join(name)).expect("the fixture reads");
            for line in text.lines() {
                if let Ok(fact) = otlp::decode_line(line)
                    && seen.insert(line.to_owned())
                {
                    facts.push(fact);
                }
            }
        }
        assert!(!facts.is_empty());
        facts
    }

    /// Appends every fixture fact, written by the writer `writer`, so that no request repeats one
    /// of another writer's.
    async fn append_copy(store: &PgFacts, facts: &[Fact], writer: u128) {
        let origin = Origin {
            service_name: "mintswarm-session".to_owned(),
            service_version: "0.1.0".to_owned(),
            instance_id: Uuid::from_u128(writer).hyphenated().to_string(),
            host_name: "host.example".to_owned(),
        };
        let exports: Vec<_> = facts
            .iter()
            .map(|fact| otlp::encode(fact, &origin).expect("a fixture fact encodes"))
            .collect();
        let appended = store
            .append(&exports)
            .await
            .expect("the facts are appended");
        assert!(appended.refused.is_empty(), "{appended:?}");
    }

    /// Appends copies by new writers until at least `rows` rows are stored.
    async fn fill(store: &PgFacts, rows: usize) {
        let facts = fixture_facts();
        let mut writer = 1;
        while stored(store).await.len() < rows {
            append_copy(store, &facts, writer).await;
            writer += 1;
        }
    }

    /// Every stored row, in feed order.
    async fn stored(store: &PgFacts) -> Vec<StoredFact> {
        store.page(None, 100_000).await.expect("the rows are read")
    }

    /// The bytes of each record of `page`.
    fn bytes_of(page: &ListFactsResponse) -> Vec<Vec<u8>> {
        page.records
            .iter()
            .map(|record| otlp::to_bytes(&otlp::export_of(record).expect("a case is set")))
            .collect()
    }

    /// The API listener hosted over `db`, serving `providers`.
    struct Hosted {
        addr: SocketAddr,
        receiver: Receiver,
        hosted: JoinHandle<Result<(), mintswarm_server::serve::ServeError>>,
    }

    impl Hosted {
        async fn start(
            db: &TestDatabase,
            providers: BTreeMap<ProviderId, ProviderSettings>,
        ) -> Self {
            let secret = Secret::new(b"a fact feed test secret".to_vec()).expect("a secret");
            let (receiver, deliveries) = Receiver::channel(secret, Limits::default());
            let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
                .await
                .expect("a port");
            let addr = listener.local_addr().expect("bound");
            let queue = queue_on(db).await;
            let services = async move {
                api_services(
                    queue,
                    ProjectAdmission::default(),
                    GitHost::default(),
                    KeeperFilers::new(
                        "http://127.0.0.1:9",
                        RetryPolicy::default(),
                        BTreeMap::new(),
                    ),
                    &providers,
                    None,
                )
            };
            let routes = ProjectRoutes::new(&[]).expect("no repository is shared");
            let senders = ProjectSenders::new(Senders::new(&Trust::default(), Vec::new()), routes);
            let hosted = tokio::spawn(host(
                Arc::new(MemoryWatchLog::new()),
                senders,
                deliveries,
                ApiListener::with_api(listener, services),
                Retention::new(Duration::from_secs(86_400), 100).expect("valid retention"),
                None,
                |_| {},
            ));
            Self {
                addr,
                receiver,
                hosted,
            }
        }

        async fn client(&self) -> FactsServiceClient<Channel> {
            let channel = Channel::from_shared(format!("http://{}", self.addr))
                .expect("a URL")
                .connect()
                .await
                .expect("the API listener accepts connections");
            FactsServiceClient::new(channel)
        }

        /// `GET path`: its status and body.
        async fn get(&self, path: &str) -> (u16, String) {
            let response = tokio::time::timeout(
                DEADLINE,
                reqwest::get(format!("http://{}{path}", self.addr)),
            )
            .await
            .expect("an answer in time")
            .expect("the API listener answers HTTP");
            let status = response.status().as_u16();
            (status, response.text().await.expect("a body"))
        }

        async fn stop(self) {
            self.receiver.close_queue();
            tokio::time::timeout(DEADLINE, self.hosted)
                .await
                .expect("the host stops in time")
                .expect("the host task ends")
                .expect("the host stops cleanly");
        }
    }

    /// The page after `after`, at most `limit`, over gRPC.
    async fn list(
        client: &mut FactsServiceClient<Channel>,
        after: &str,
        limit: i32,
    ) -> ListFactsResponse {
        tokio::time::timeout(
            DEADLINE,
            client.list_facts(ListFactsRequest {
                after: after.to_owned(),
                limit,
            }),
        )
        .await
        .expect("an answer in time")
        .expect("ListFacts answers")
        .into_inner()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn no_cursor_gives_the_oldest_rows_first_as_stored() {
        let db = database().await;
        let facts = store(&db);
        fill(&facts, 250).await;
        let rows = stored(&facts).await;
        let hosted = Hosted::start(&db, BTreeMap::new()).await;
        let mut client = hosted.client().await;

        let page = list(&mut client, "", 0).await;
        assert_eq!(page.records.len(), 50);
        let first: Vec<Vec<u8>> = rows[..50].iter().map(|row| row.bytes.clone()).collect();
        assert_eq!(bytes_of(&page), first);
        assert_eq!(page.next, rows[49].feed_id.hyphenated().to_string());

        let page = list(&mut client, "", 500).await;
        assert_eq!(page.records.len(), 200);
        let first: Vec<Vec<u8>> = rows[..200].iter().map(|row| row.bytes.clone()).collect();
        assert_eq!(bytes_of(&page), first);

        hosted.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_consumer_resuming_from_its_last_next_gets_every_row_once() {
        let db = database().await;
        let facts = store(&db);
        let fixture = fixture_facts();
        append_copy(&facts, &fixture, 1).await;
        let hosted = Hosted::start(&db, BTreeMap::new()).await;
        let mut client = hosted.client().await;

        let appender = {
            let facts = facts.clone();
            let fixture = fixture.clone();
            tokio::spawn(async move {
                for writer in 2..8 {
                    append_copy(&facts, &fixture, writer).await;
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
        };
        let mut collected = Vec::new();
        let mut cursor = String::new();
        loop {
            let page = list(&mut client, &cursor, 3).await;
            if page.records.is_empty() {
                assert_eq!(page.next, cursor);
                break;
            }
            collected.extend(bytes_of(&page));
            cursor = page.next;
        }
        tokio::time::timeout(DEADLINE, appender)
            .await
            .expect("the appender ends in time")
            .expect("the appender succeeds");
        append_copy(&facts, &fixture, 8).await;
        loop {
            let page = list(&mut client, &cursor, 3).await;
            if page.records.is_empty() {
                break;
            }
            collected.extend(bytes_of(&page));
            cursor = page.next;
        }

        let rows: Vec<Vec<u8>> = stored(&facts)
            .await
            .into_iter()
            .map(|row| row.bytes)
            .collect();
        assert_eq!(rows.len(), fixture.len() * 8);
        assert_eq!(collected, rows);

        hosted.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bad_requests_are_refused_and_a_cursor_past_the_head_is_kept() {
        let db = database().await;
        let facts = store(&db);
        append_copy(&facts, &fixture_facts(), 1).await;
        let head = stored(&facts).await.last().expect("a row").feed_id;
        let hosted = Hosted::start(&db, BTreeMap::new()).await;
        let mut client = hosted.client().await;

        for (after, limit) in [("not-a-uuid", 0), ("", -1)] {
            let refused = client
                .list_facts(ListFactsRequest {
                    after: after.to_owned(),
                    limit,
                })
                .await
                .expect_err("a bad request");
            assert_eq!(refused.code(), Code::InvalidArgument, "{after} {limit}");
        }
        let (status, body) = hosted.get("/v1/facts?after=not-a-uuid").await;
        assert_eq!(status, 400, "{body}");

        assert_ne!(head, Uuid::max());
        let past = [
            Uuid::from_u128(head.as_u128() + 1).hyphenated().to_string(),
            "ffffffff-ffff-7fff-bfff-ffffffffffff".to_owned(),
        ];
        for cursor in past {
            let page = list(&mut client, &cursor, 0).await;
            assert!(page.records.is_empty(), "{cursor}");
            assert_eq!(page.next, cursor);
        }

        hosted.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn http_json_answers_what_grpc_does_and_openapi_lists_the_route() {
        let db = database().await;
        let facts = store(&db);
        append_copy(&facts, &fixture_facts(), 1).await;
        let hosted = Hosted::start(&db, BTreeMap::new()).await;
        let mut client = hosted.client().await;

        let grpc = list(&mut client, "", 2).await;
        assert_eq!(grpc.records.len(), 2);
        let (status, body) = hosted.get("/v1/facts?limit=2").await;
        assert_eq!(status, 200, "{body}");
        let descriptor = mintswarm_proto::descriptor_pool()
            .expect("the descriptors decode")
            .get_message_by_name("mintswarm.facts.v1.ListFactsResponse")
            .expect("the facts contract's message");
        let mut json = serde_json::Deserializer::from_str(&body);
        let http: ListFactsResponse = DynamicMessage::deserialize(descriptor, &mut json)
            .expect("ProtoJSON")
            .transcode_to()
            .expect("the generated type");
        assert_eq!(http, grpc);

        let (status, body) = hosted.get("/openapi.json").await;
        assert_eq!(status, 200, "{body}");
        let document: serde_json::Value = serde_json::from_str(&body).expect("a JSON document");
        assert!(document["paths"].get("/v1/facts").is_some(), "{body}");

        hosted.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn get_report_is_unimplemented() {
        let db = database().await;
        let hosted = Hosted::start(&db, BTreeMap::new()).await;
        let mut client = hosted.client().await;

        let refused = client
            .get_report(GetReportRequest {
                window: "2026-11-01..2026-12-01".to_owned(),
                by: FactsReportGrouping::Item.into(),
                format: FactsReportFormat::Markdown.into(),
                at: None,
            })
            .await
            .expect_err("GetReport is not served yet");
        assert_eq!(refused.code(), Code::Unimplemented);
        let (status, body) = hosted.get("/v1/facts/report").await;
        assert_eq!(status, 501, "{body}");

        hosted.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn with_a_login_provider_both_rpcs_need_a_session() {
        let db = database().await;
        let providers = BTreeMap::from([(
            ProviderId("token".to_owned()),
            ProviderSettings {
                kind: ProviderKind::Token,
                session_limits: SessionLimits::default(),
            },
        )]);
        let hosted = Hosted::start(&db, providers).await;
        let mut client = hosted.client().await;

        let refused = [
            client.list_facts(ListFactsRequest::default()).await.err(),
            client.get_report(GetReportRequest::default()).await.err(),
        ];
        for status in refused {
            let status = status.expect("the RPC needs a session");
            assert_eq!(status.code(), Code::Unauthenticated, "{status:?}");
        }

        hosted.stop().await;
    }
}

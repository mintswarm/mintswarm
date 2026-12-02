//! The OSV source against a scripted transport that records each method, URL and body and
//! answers from a responder.

use std::sync::Mutex;

use serde_json::{Value, json};

use super::{
    Advisory, AdvisoryError, AdvisorySource, CHUNK, Ecosystem, MAX_PAGES, OSV_SOURCE, OsvSource,
    Package, TEXT_CAP,
};
use crate::tool::dependencies::transport::{Method, QUERYBATCH, Transport, TransportError};

/// One request the scripted transport received.
#[derive(Clone, Debug)]
struct Call {
    method: Method,
    url: String,
    body: Option<Value>,
}

/// The responder's answer to a call.
type Respond = dyn Fn(&Call) -> Result<Value, TransportError> + Send + Sync;

/// A transport that records each call and answers through a responder.
struct Scripted {
    calls: Mutex<Vec<Call>>,
    respond: Box<Respond>,
}

impl Scripted {
    fn new(
        respond: impl Fn(&Call) -> Result<Value, TransportError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            respond: Box::new(respond),
        }
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn posts(&self) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|call| call.method == Method::Post)
            .collect()
    }

    fn gets(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|call| call.method == Method::Get)
            .map(|call| call.url)
            .collect()
    }
}

impl Transport for Scripted {
    fn request(
        &self,
        method: Method,
        url: &str,
        _cap: usize,
        body: Option<&[u8]>,
    ) -> Result<Vec<u8>, TransportError> {
        let call = Call {
            method,
            url: url.to_owned(),
            body: body.map(|body| serde_json::from_slice(body).unwrap()),
        };
        self.calls.lock().unwrap().push(call.clone());
        (self.respond)(&call).map(|value| value.to_string().into_bytes())
    }
}

fn crate_at(name: &str, version: &str) -> Package {
    Package {
        ecosystem: Ecosystem::Crates,
        name: name.to_owned(),
        version: version.to_owned(),
    }
}

/// The queries of a batch query's body.
fn queries(call: &Call) -> Vec<Value> {
    call.body.as_ref().unwrap()["queries"]
        .as_array()
        .unwrap()
        .clone()
}

/// A batch query's results: for each query, the ids `ids` gives for it and the token `token`
/// gives, when there is one.
fn results(
    call: &Call,
    ids: impl Fn(&Value) -> Vec<String>,
    token: impl Fn(&Value) -> Option<String>,
) -> Value {
    let results: Vec<Value> = queries(call)
        .iter()
        .map(|query| {
            let vulns: Vec<Value> = ids(query)
                .into_iter()
                .map(|id| json!({ "id": id, "modified": "2026-01-01T00:00:00Z" }))
                .collect();
            let mut result = json!({ "vulns": vulns });
            if let Some(token) = token(query) {
                result["next_page_token"] = Value::from(token);
            }
            result
        })
        .collect();
    json!({ "results": results })
}

/// The OSV entry for `id`.
fn entry(id: &str) -> Value {
    json!({ "id": id, "summary": format!("summary of {id}"), "aliases": [] })
}

/// The id a details URL asks for, percent-decoded.
fn vuln_id(url: &str) -> String {
    let encoded = url
        .strip_prefix("https://api.osv.dev/v1/vulns/")
        .unwrap()
        .as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < encoded.len() {
        if encoded[at] == b'%' {
            let hex = std::str::from_utf8(&encoded[at + 1..at + 3]).unwrap();
            out.push(u8::from_str_radix(hex, 16).unwrap());
            at += 3;
        } else {
            out.push(encoded[at]);
            at += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

/// A responder that gives each package the ids `ids` gives for its name, on one page, and the
/// plain entry for every id.
fn responder(
    ids: impl Fn(&str) -> Vec<String> + Send + Sync + 'static,
) -> impl Fn(&Call) -> Result<Value, TransportError> + Send + Sync + 'static {
    move |call| match call.method {
        Method::Post => Ok(results(
            call,
            |query| ids(query["package"]["name"].as_str().unwrap()),
            |_| None,
        )),
        Method::Get => Ok(entry(&vuln_id(&call.url))),
    }
}

fn ids_of(list: &[&str]) -> Vec<String> {
    list.iter().map(|id| (*id).to_owned()).collect()
}

fn advisory_ids(advisories: &[Advisory]) -> Vec<&str> {
    advisories
        .iter()
        .map(|advisory| advisory.id.as_str())
        .collect()
}

#[test]
fn queries_go_in_chunks() {
    let transport = Scripted::new(responder(|_| Vec::new()));
    let packages: Vec<Package> = (0..2500)
        .map(|index| crate_at(&format!("c{index}"), "1.0.0"))
        .collect();
    let answer = OsvSource::new(&transport).query(&packages).unwrap();
    let posts = transport.posts();
    let sizes: Vec<usize> = posts.iter().map(|call| queries(call).len()).collect();
    assert_eq!(sizes, vec![CHUNK, CHUNK, 500]);
    assert!(posts.iter().all(|call| call.url == QUERYBATCH));
    assert_eq!(
        queries(&posts[0])[0],
        json!({ "package": { "ecosystem": "crates.io", "name": "c0" }, "version": "1.0.0" })
    );
    assert_eq!(answer.len(), 2500);
    assert!(answer.values().all(|value| value == &Ok(Vec::new())));
}

#[test]
fn npm_packages_name_their_ecosystem() {
    let transport = Scripted::new(responder(|_| Vec::new()));
    let package = Package {
        ecosystem: Ecosystem::Npm,
        name: "@scope/pkg".to_owned(),
        version: "2.0.0".to_owned(),
    };
    OsvSource::new(&transport).query(&[package]).unwrap();
    let posts = transport.posts();
    assert_eq!(queries(&posts[0])[0]["package"]["ecosystem"], "npm");
}

#[test]
fn duplicate_packages_are_queried_once() {
    let transport = Scripted::new(responder(|_| Vec::new()));
    let a = crate_at("a", "1.0.0");
    let b = crate_at("b", "1.0.0");
    let answer = OsvSource::new(&transport)
        .query(&[a.clone(), b.clone(), a.clone()])
        .unwrap();
    let names: Vec<Value> = queries(&transport.posts()[0])
        .iter()
        .map(|query| query["package"]["name"].clone())
        .collect();
    assert_eq!(names, vec![json!("a"), json!("b")]);
    assert_eq!(answer.keys().cloned().collect::<Vec<_>>(), vec![a, b]);
}

#[test]
fn no_packages_send_nothing() {
    let transport = Scripted::new(responder(|_| Vec::new()));
    let answer = OsvSource::new(&transport).query(&[]).unwrap();
    assert!(answer.is_empty());
    assert!(transport.calls().is_empty());
}

#[test]
fn pages_are_followed_and_merged() {
    let transport = Scripted::new(|call: &Call| match call.method {
        Method::Post => Ok(results(
            call,
            |query| match query.get("page_token").and_then(Value::as_str) {
                None => ids_of(&["RUSTSEC-1", "RUSTSEC-2"]),
                Some(_) => ids_of(&["RUSTSEC-2", "RUSTSEC-3"]),
            },
            |query| query.get("page_token").is_none().then(|| "next".to_owned()),
        )),
        Method::Get => Ok(entry(&vuln_id(&call.url))),
    });
    let packages = [crate_at("a", "1.0.0")];
    let package = &packages[0];
    let answer = OsvSource::new(&transport).query(&packages).unwrap();
    let posts = transport.posts();
    assert_eq!(posts.len(), 2);
    assert_eq!(queries(&posts[1])[0]["page_token"], "next");
    let advisories = answer[package].as_ref().unwrap();
    assert_eq!(
        advisory_ids(advisories),
        vec!["RUSTSEC-1", "RUSTSEC-2", "RUSTSEC-3"]
    );
    assert_eq!(transport.gets().len(), 3);
}

/// A responder whose single package has `pages` pages.
fn paged(pages: usize) -> Scripted {
    Scripted::new(move |call: &Call| match call.method {
        Method::Post => Ok(results(
            call,
            |_| Vec::new(),
            |query| {
                let page: usize = query
                    .get("page_token")
                    .and_then(Value::as_str)
                    .map_or(1, |token| token.parse().unwrap());
                (page < pages).then(|| (page + 1).to_string())
            },
        )),
        Method::Get => Ok(entry(&vuln_id(&call.url))),
    })
}

#[test]
fn more_pages_than_the_bound_fail_the_query() {
    let transport = paged(MAX_PAGES + 1);
    let result = OsvSource::new(&transport).query(&[crate_at("a", "1.0.0")]);
    assert_eq!(result, Err(AdvisoryError::TooManyPages));
    assert_eq!(transport.posts().len(), MAX_PAGES);
}

#[test]
fn the_bound_itself_is_followed() {
    let transport = paged(MAX_PAGES);
    let answer = OsvSource::new(&transport)
        .query(&[crate_at("a", "1.0.0")])
        .unwrap();
    assert_eq!(answer.len(), 1);
    assert_eq!(transport.posts().len(), MAX_PAGES);
}

#[test]
fn a_results_length_mismatch_fails_the_query() {
    let transport = Scripted::new(|_: &Call| Ok(json!({ "results": [{}] })));
    let result =
        OsvSource::new(&transport).query(&[crate_at("a", "1.0.0"), crate_at("b", "1.0.0")]);
    assert_eq!(result, Err(AdvisoryError::Mismatch));
}

#[test]
fn a_failed_batch_query_fails_the_query() {
    let transport = Scripted::new(|_: &Call| Err(TransportError::Status(500)));
    let result = OsvSource::new(&transport).query(&[crate_at("a", "1.0.0")]);
    assert!(
        matches!(result, Err(AdvisoryError::Transport { .. })),
        "{result:?}"
    );
}

#[test]
fn details_are_fetched_by_get() {
    let transport = Scripted::new(responder(|name| match name {
        "a" => ids_of(&["GHSA-xxxx-yyyy", "ODD/ID 1"]),
        _ => Vec::new(),
    }));
    let packages = [crate_at("a", "1.0.0")];
    let package = &packages[0];
    let answer = OsvSource::new(&transport).query(&packages).unwrap();
    let details: Vec<Call> = transport
        .calls()
        .into_iter()
        .filter(|call| call.url.contains("/v1/vulns/"))
        .collect();
    assert_eq!(details.len(), 2);
    assert!(
        details
            .iter()
            .all(|call| call.method == Method::Get && call.body.is_none())
    );
    assert_eq!(
        transport.gets(),
        vec![
            "https://api.osv.dev/v1/vulns/GHSA-xxxx-yyyy",
            "https://api.osv.dev/v1/vulns/ODD%2FID%201",
        ]
    );
    assert_eq!(answer[package].as_ref().unwrap().len(), 2);
}

#[test]
fn an_id_seen_twice_is_fetched_once() {
    let transport = Scripted::new(responder(|_| ids_of(&["RUSTSEC-1"])));
    let a = crate_at("a", "1.0.0");
    let b = crate_at("b", "1.0.0");
    let answer = OsvSource::new(&transport)
        .query(&[a.clone(), b.clone()])
        .unwrap();
    assert_eq!(transport.gets().len(), 1);
    assert_eq!(
        advisory_ids(answer[&a].as_ref().unwrap()),
        vec!["RUSTSEC-1"]
    );
    assert_eq!(
        advisory_ids(answer[&b].as_ref().unwrap()),
        vec!["RUSTSEC-1"]
    );
}

#[test]
fn withdrawn_entries_are_dropped() {
    let transport = Scripted::new(|call: &Call| match call.method {
        Method::Post => Ok(results(
            call,
            |_| ids_of(&["GONE", "NULL", "EMPTY", "LIVE"]),
            |_| None,
        )),
        Method::Get => {
            let id = vuln_id(&call.url);
            let mut entry = entry(&id);
            match id.as_str() {
                "GONE" => entry["withdrawn"] = json!("2026-01-01T00:00:00Z"),
                "NULL" => entry["withdrawn"] = Value::Null,
                "EMPTY" => entry["withdrawn"] = json!(""),
                _ => {}
            }
            Ok(entry)
        }
    });
    let packages = [crate_at("a", "1.0.0")];
    let package = &packages[0];
    let answer = OsvSource::new(&transport).query(&packages).unwrap();
    assert_eq!(
        advisory_ids(answer[package].as_ref().unwrap()),
        vec!["EMPTY", "LIVE", "NULL"]
    );
}

#[test]
fn a_wrong_entry_fails_only_its_package() {
    let transport = Scripted::new(|call: &Call| match call.method {
        Method::Post => Ok(results(
            call,
            |query| match query["package"]["name"].as_str() {
                Some("a") => ids_of(&["ASKED"]),
                _ => ids_of(&["FINE"]),
            },
            |_| None,
        )),
        Method::Get => match vuln_id(&call.url).as_str() {
            "ASKED" => Ok(entry("OTHER")),
            id => Ok(entry(id)),
        },
    });
    let a = crate_at("a", "1.0.0");
    let b = crate_at("b", "1.0.0");
    let answer = OsvSource::new(&transport)
        .query(&[a.clone(), b.clone()])
        .unwrap();
    assert!(
        matches!(answer[&a], Err(AdvisoryError::WrongEntry { .. })),
        "{:?}",
        answer[&a]
    );
    assert_eq!(advisory_ids(answer[&b].as_ref().unwrap()), vec!["FINE"]);
}

#[test]
fn a_failed_details_fetch_fails_only_its_package() {
    let transport = Scripted::new(|call: &Call| match call.method {
        Method::Post => Ok(results(
            call,
            |query| match query["package"]["name"].as_str() {
                Some("a") => ids_of(&["BROKEN", "FINE"]),
                _ => ids_of(&["FINE"]),
            },
            |_| None,
        )),
        Method::Get => match vuln_id(&call.url).as_str() {
            "BROKEN" => Err(TransportError::Status(404)),
            id => Ok(entry(id)),
        },
    });
    let a = crate_at("a", "1.0.0");
    let b = crate_at("b", "1.0.0");
    let answer = OsvSource::new(&transport)
        .query(&[a.clone(), b.clone()])
        .unwrap();
    assert!(
        matches!(answer[&a], Err(AdvisoryError::Transport { .. })),
        "{:?}",
        answer[&a]
    );
    assert_eq!(advisory_ids(answer[&b].as_ref().unwrap()), vec!["FINE"]);
}

#[test]
fn aliases_are_sorted_and_texts_capped() {
    let long = "é".repeat(TEXT_CAP + 10);
    let summary = long.clone();
    let transport = Scripted::new(move |call: &Call| match call.method {
        Method::Post => Ok(results(call, |_| ids_of(&["RUSTSEC-1"]), |_| None)),
        Method::Get => Ok(json!({
            "id": "RUSTSEC-1",
            "summary": summary,
            "aliases": ["GHSA-b", 7, "CVE-2026-1", "GHSA-a"],
        })),
    });
    let packages = [crate_at("a", "1.0.0")];
    let package = &packages[0];
    let answer = OsvSource::new(&transport).query(&packages).unwrap();
    let advisory = &answer[package].as_ref().unwrap()[0];
    assert_eq!(advisory.aliases, vec!["CVE-2026-1", "GHSA-a", "GHSA-b"]);
    assert_eq!(advisory.summary.chars().count(), TEXT_CAP);
    assert!(long.starts_with(&advisory.summary));
    assert_eq!(advisory.source, OSV_SOURCE);
}

#[test]
fn the_summary_falls_back_to_the_details() {
    let transport = Scripted::new(|call: &Call| match call.method {
        Method::Post => Ok(results(call, |_| ids_of(&["NONE", "EMPTY"]), |_| None)),
        Method::Get => {
            let id = vuln_id(&call.url);
            let mut entry = json!({ "id": id, "details": format!("details of {id}") });
            if id == "EMPTY" {
                entry["summary"] = json!("");
            }
            Ok(entry)
        }
    });
    let packages = [crate_at("a", "1.0.0")];
    let package = &packages[0];
    let answer = OsvSource::new(&transport).query(&packages).unwrap();
    let summaries: Vec<&str> = answer[package]
        .as_ref()
        .unwrap()
        .iter()
        .map(|advisory| advisory.summary.as_str())
        .collect();
    assert_eq!(summaries, vec!["details of EMPTY", "details of NONE"]);
}

#[test]
fn advisories_are_sorted_by_id() {
    let transport = Scripted::new(responder(|_| ids_of(&["RUSTSEC-3", "GHSA-1", "RUSTSEC-2"])));
    let packages = [crate_at("a", "1.0.0")];
    let package = &packages[0];
    let answer = OsvSource::new(&transport).query(&packages).unwrap();
    assert_eq!(
        advisory_ids(answer[package].as_ref().unwrap()),
        vec!["GHSA-1", "RUSTSEC-2", "RUSTSEC-3"]
    );
    assert_eq!(OsvSource::new(&transport).name(), OSV_SOURCE);
}

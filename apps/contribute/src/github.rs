//! What GitHub is asked, over its REST API. Every call blocks: on a
//! worker, never a looper.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The repository reports go to (`OLO_CONTRIBUTE_REPO` for another).
pub fn repo() -> String {
    std::env::var("OLO_CONTRIBUTE_REPO").ok().filter(|r| valid_repo(r)).unwrap_or_else(|| "benmyles/olo".into())
}

/// `owner/name`, in the letters GitHub allows: it goes into addresses.
fn valid_repo(repo: &str) -> bool {
    let part = |s: &str| !s.is_empty() && s != "." && s != ".." && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    repo.split_once('/').is_some_and(|(owner, name)| part(owner) && part(name))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    /// Olo's maintainers asked for something.
    ChangesAsked,
    NeedsInfo,
    Draft,
    Open,
    Triaging,
    Accepted,
    InProgress,
    Reviewing,
    Integrating,
    OnMain,
    Merged,
    Released,
    Declined,
    Closed,
}

impl Status {
    pub fn words(self) -> &'static str {
        match self {
            Status::ChangesAsked => "Changes Asked",
            Status::NeedsInfo => "Needs Info",
            Status::Draft => "Draft",
            Status::Open => "Open",
            Status::Triaging => "Triaging",
            Status::Accepted => "Accepted",
            Status::InProgress => "In Progress",
            Status::Reviewing => "Reviewing",
            Status::Integrating => "Integrating",
            Status::OnMain => "On Main",
            Status::Merged => "Merged",
            Status::Released => "Released",
            Status::Declined => "Declined",
            Status::Closed => "Closed",
        }
    }

    /// It waits for the person who opened it.
    pub fn needs_you(self) -> bool {
        matches!(self, Status::ChangesAsked | Status::NeedsInfo)
    }

    /// Its place when sorted by status: what waits for you, then what is
    /// open, the nearest to landing first, then what landed, then what
    /// was closed without landing.
    pub fn rank(self) -> u32 {
        match self {
            Status::ChangesAsked => 0,
            Status::NeedsInfo => 1,
            Status::Integrating => 2,
            Status::Reviewing => 3,
            Status::InProgress => 4,
            Status::Accepted => 5,
            Status::Triaging => 6,
            Status::Open => 7,
            Status::Draft => 8,
            Status::OnMain => 9,
            Status::Merged => 10,
            Status::Released => 11,
            Status::Declined => 12,
            Status::Closed => 13,
        }
    }

    pub fn done(self) -> bool {
        matches!(self, Status::OnMain | Status::Merged | Status::Released | Status::Declined | Status::Closed)
    }

    /// Read from Olo's labels first. A pull request taken in part is
    /// closed on GitHub and never marked merged, and only its label says
    /// that its work landed.
    fn of(labels: &[&str], open: bool, merged: bool, draft: bool) -> Status {
        let has = |name: &str| labels.iter().any(|l| l.strip_prefix("olo: ") == Some(name));
        if has("released") {
            return Status::Released;
        }
        if has("on main") {
            return Status::OnMain;
        }
        if merged {
            return Status::Merged;
        }
        if !open {
            return if has("declined") { Status::Declined } else { Status::Closed };
        }
        let labelled = [
            ("changes asked", Status::ChangesAsked),
            ("needs info", Status::NeedsInfo),
            ("integrating", Status::Integrating),
            ("reviewing", Status::Reviewing),
            ("in progress", Status::InProgress),
            ("accepted", Status::Accepted),
            ("triaging", Status::Triaging),
        ];
        labelled.into_iter().find(|(name, _)| has(name)).map_or(if draft { Status::Draft } else { Status::Open }, |(_, s)| s)
    }
}

/// An issue or a pull request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub number: u64,
    pub title: String,
    pub pull_request: bool,
    pub status: Status,
    pub url: String,
    /// Seconds since 1970.
    pub updated: i64,
}

fn item(v: &Value) -> Option<Item> {
    let labels: Vec<&str> = v["labels"].as_array().into_iter().flatten().filter_map(|l| l["name"].as_str()).collect();
    let merged = v["pull_request"]["merged_at"].is_string();
    Some(Item {
        number: v["number"].as_u64()?,
        title: v["title"].as_str()?.to_owned(),
        pull_request: v["pull_request"].is_object(),
        status: Status::of(&labels, v["state"] == "open", merged, v["draft"] == true),
        url: v["html_url"].as_str().filter(|u| u.starts_with("https://"))?.to_owned(),
        updated: v["updated_at"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map_or(0, |t| t.timestamp()),
    })
}

/// What waits for you first, then what is open, then what is done, each
/// the latest first.
pub fn in_order(items: &mut [Item]) {
    items.sort_by_key(|i| (!i.status.needs_you(), i.status.done(), std::cmp::Reverse(i.updated)));
}

pub struct Client {
    agent: ureq::Agent,
    api: String,
    token: Option<String>,
}

impl Client {
    pub fn new() -> Result<Client, String> {
        let api = std::env::var("OLO_GITHUB_API").unwrap_or_else(|_| "https://api.github.com".into());
        Client::at(api.trim_end_matches('/'))
    }

    /// A token goes over https alone. A server on this computer is a
    /// test's, and is given a token that is nobody's.
    fn at(api: &str) -> Result<Client, String> {
        let token = if api.starts_with("https://") {
            olo_system::github::token().map(|(t, _)| t)
        } else if api.starts_with("http://127.0.0.1:") {
            Some("made-up".into())
        } else {
            return Err(olo_kit::tr!("{} isn’t an https address", api));
        };
        olo_pqc::tls::install_default();
        let tls = ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build();
        let agent = ureq::Agent::config_builder().tls_config(tls).user_agent("Olo Contribute").timeout_global(Some(Duration::from_secs(20))).http_status_as_error(false).build().into();
        Ok(Client { agent, api: api.to_owned(), token })
    }

    pub fn signed_in(&self) -> bool {
        self.token.is_some()
    }

    fn get(&self, path: &str) -> Result<Value, String> {
        let url = format!("{}{path}", self.api);
        let resp = olo_net::across_changes(Duration::from_secs(10), || {
            let mut req = self.agent.get(&url).header("Accept", "application/vnd.github+json").header("X-GitHub-Api-Version", "2022-11-28");
            if let Some(t) = &self.token {
                req = req.header("Authorization", &format!("Bearer {t}"));
            }
            req.call()
        })
        .map_err(|e| olo_kit::tr!("GitHub couldn’t be reached: {}", e))?;
        answer(resp)
    }

    fn search(&self, terms: &str) -> Result<Vec<Item>, String> {
        let found = self.get(&format!("/search/issues?q=repo:{}+{terms}&sort=updated&order=desc&per_page=100", repo()))?;
        Ok(found["items"].as_array().into_iter().flatten().filter_map(item).collect())
    }

    /// Your issues and pull requests, the latest hundred.
    pub fn mine(&self) -> Result<Vec<Item>, String> {
        if !self.signed_in() {
            return Err(olo_kit::words::tr("Olo isn’t signed in to GitHub").into());
        }
        let mut items = self.search("author:@me")?;
        in_order(&mut items);
        Ok(items)
    }

    /// Everyone's issues, the latest hundred: what a report is compared
    /// with, here, so nothing typed is sent to look for it.
    pub fn issues(&self) -> Result<Vec<Item>, String> {
        self.search("is:issue")
    }

    /// Opens an issue, once: a request whose answer is lost may have
    /// been taken, so it is never sent again by itself.
    pub fn post(&self, title: &str, body: &str) -> Result<Item, String> {
        let Some(token) = &self.token else {
            return Err(olo_kit::words::tr("Olo isn’t signed in to GitHub").into());
        };
        let sent = serde_json::json!({ "title": title, "body": body }).to_string();
        let resp = self
            .agent
            .post(format!("{}/repos/{}/issues", self.api, repo()))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .header("Content-Type", "application/json")
            .header("Authorization", &format!("Bearer {token}"))
            .send(sent.as_str())
            .map_err(|e| olo_kit::tr!("No answer from GitHub ({}). Look in My Work before you post again: the issue may be there.", e))?;
        item(&answer(resp)?).ok_or_else(|| olo_kit::words::tr("GitHub’s answer couldn’t be read. Look in My Work before you post again: the issue may be there.").into())
    }
}

fn answer(resp: ureq::http::Response<ureq::Body>) -> Result<Value, String> {
    let status = resp.status().as_u16();
    let body = resp.into_body().into_with_config().limit(8 << 20).read_to_string().map_err(|e| e.to_string())?;
    let value: Value = serde_json::from_str(&body).unwrap_or_default();
    match status {
        200 | 201 => Ok(value),
        401 => Err(olo_kit::words::tr("GitHub didn’t take the sign-in: it may have expired").into()),
        _ => Err(match value["message"].as_str() {
            Some(why) => olo_kit::tr!("GitHub answered {}: {}", status, why),
            None => olo_kit::tr!("GitHub answered {}", status),
        }),
    }
}

/// GitHub's own page for a new issue, filled in, for someone Olo has no
/// sign-in for. None where the report is too long for an address.
pub fn new_issue_page(title: &str, body: &str) -> Option<String> {
    let enc = |s: &str| -> String { s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect() };
    let url = format!("https://github.com/{}/issues/new?title={}&body={}", repo(), enc(title), enc(body));
    (url.len() < 7_500).then_some(url)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};

    use super::*;

    /// The wrong status would tell a contributor their landed work was
    /// turned down, or hide that something waits for them.
    #[test]
    fn labels_say_where_work_stands() {
        assert_eq!(Status::of(&["bug", "olo: on main"], false, false, false), Status::OnMain, "taken in part: closed, not merged");
        assert_eq!(Status::of(&["olo: released"], false, true, false), Status::Released);
        assert_eq!(Status::of(&["olo: needs info"], false, false, false), Status::Closed, "closed: nothing waits for you");
        assert_eq!(Status::of(&["olo: accepted", "olo: changes asked"], true, false, false), Status::ChangesAsked);
        assert_eq!(Status::of(&[], true, false, true), Status::Draft);
    }

    /// Serves one request on this computer with `reply`, and gives back
    /// what was asked.
    fn served(status: &'static str, reply: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let asked = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let (mut head, mut length) = (String::new(), 0);
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
                if line.trim().is_empty() {
                    break;
                }
                head += &line;
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            write!(reader.get_mut(), "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
            head + "\n" + &String::from_utf8(body).unwrap()
        });
        (api, asked)
    }

    /// The issue reaches the right repository as it was reviewed, and
    /// GitHub's refusal reaches the person in its words.
    #[test]
    fn an_issue_is_posted_as_written_and_a_refusal_is_said() {
        let (api, asked) = served("201 Created", r#"{"number":7,"title":"T","state":"open","html_url":"https://github.com/o/r/issues/7","updated_at":"2026-12-19T10:00:00Z"}"#);
        let made = Client::at(&api).unwrap().post("A “quoted” title", "line one\nline two").unwrap();
        assert_eq!((made.number, made.status, made.pull_request), (7, Status::Open, false));
        let asked = asked.join().unwrap();
        assert!(asked.starts_with("POST /repos/benmyles/olo/issues "), "{asked}");
        let body: Value = serde_json::from_str(asked.lines().last().unwrap()).unwrap();
        assert_eq!((body["title"].as_str(), body["body"].as_str()), (Some("A “quoted” title"), Some("line one\nline two")));

        let (api, asked) = served("410 Gone", r#"{"message":"Issues are disabled for this repo"}"#);
        let refused = Client::at(&api).unwrap().post("T", "B").unwrap_err();
        asked.join().unwrap();
        assert!(refused.contains("Issues are disabled"), "{refused}");
    }

    /// A sign-in sent in the clear could be read on the way.
    #[test]
    fn a_sign_in_never_goes_over_plain_http() {
        assert!(Client::at("http://api.example.org").is_err());
        assert!(Client::at("http://127.0.0.1.example.org").is_err());
    }
}

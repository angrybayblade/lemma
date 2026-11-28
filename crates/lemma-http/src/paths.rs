//! HTTP paths in one canonical form, so a consumer's URL and an operation's
//! template can be compared.
//!
//! Parameters are written differently everywhere: `{id}` in `OpenAPI`,
//! `${id}` or `:id` in code, `[id]` in Next.js file names. Each becomes
//! `{}`. A scheme and host, a query string, text after the path, and a
//! trailing slash are dropped.
//!
//! Strings in code are paths only if they contain a *marker*: a leading
//! segment the services being checked actually serve, such as `/v1/`
//! ([`path_markers`]). Without one, every string starting with `/` would be
//! taken for a request.
//!
//! A URL that writes its host out is a path of those services only when
//! the host is theirs: one their documents name (`own_hosts`). Otherwise
//! `https://slack.com/api` would be a call of a service's own `/api`. A
//! host that is computed (`${HOST}/v1/users`) may be theirs, and a base
//! URL names a base whatever its host, since deployments differ.

/// The hosts a URL may write out before a path.
#[derive(Clone, Copy)]
enum Hosts<'a> {
    /// Any host, as in a base URL.
    Any,
    /// These, as their documents write them (`api.example.com`,
    /// `localhost:8080`), in any case.
    Own(&'a [String]),
}

impl Hosts<'_> {
    /// Whether a URL of `host`, written out or computed, may be theirs.
    fn may_be(self, host: &str) -> bool {
        let is_computed = host.contains(['$', '{', '%']);
        match self {
            Hosts::Any => true,
            Hosts::Own(own) => is_computed || own.iter().any(|own| own.eq_ignore_ascii_case(host)),
        }
    }
}

/// The markers that make a string in code a path: `/<first segment>/` of
/// each operation path, sorted and unique. `/v1/users/{id}` gives `/v1/`.
pub fn path_markers<'a>(operation_paths: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut markers: Vec<String> = operation_paths
        .into_iter()
        .filter_map(|path| path.split('/').find(|segment| !segment.is_empty()))
        .filter(|segment| !segment.starts_with('{'))
        .map(|segment| format!("/{segment}/"))
        .collect();
    markers.sort();
    markers.dedup();
    markers
}

/// Where the first marker starts in `raw`, if any, counting only a marker
/// at the start of a URL's path: what comes before it is nothing, a scheme
/// and one of `hosts`, or a substitution such as `${BASE}` or `%s`. A
/// marker inside another path (`@/src/lib/internal/logger`,
/// `kb/internal/`) is not one.
///
/// A marker's segment may also end the path (`https://shop.example/orders`
/// for `/orders/`), or be followed by a query or fragment.
fn marker_start(raw: &str, markers: &[String], hosts: Hosts<'_>) -> Option<usize> {
    markers
        .iter()
        .flat_map(|marker| {
            let segment = marker.trim_end_matches('/');
            raw.match_indices(segment)
                .filter(move |(at, _)| ends_segment(&raw[at + segment.len()..]))
                .map(|(at, _)| at)
        })
        .filter(|at| starts_url_path(&raw[..*at], hosts))
        .min()
}

/// Whether `after` begins where a path segment ends: a slash, a query, a
/// fragment, the end of the path, or a character a path cannot hold.
fn ends_segment(after: &str) -> bool {
    after.chars().next().is_none_or(|next| {
        let is_path_character = next.is_alphanumeric() || matches!(next, '.' | '_' | '-' | '~');
        !is_path_character
    })
}

/// Whether `before` can precede a URL's path: it ends in something that
/// cannot be part of a path (a space, a quote), a substitution, or is a
/// scheme and one of `hosts`.
fn starts_url_path(before: &str, hosts: Hosts<'_>) -> bool {
    let Some(last) = before.chars().next_back() else {
        return true;
    };
    if last == '}' || last == '$' || before.ends_with("%s") {
        return true;
    }
    let is_path_character =
        last.is_alphanumeric() || matches!(last, '.' | '_' | '-' | '/' | '@' | '~');
    if !is_path_character {
        return true;
    }
    let url_start = before
        .rfind(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | '='))
        .map_or(before, |at| &before[at + 1..]);
    let Some((scheme, host)) = url_start.split_once("://") else {
        return false;
    };
    let is_scheme = !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+');
    is_scheme && !host.is_empty() && !host.contains('/') && hosts.may_be(host)
}

/// A path prefix every path of a document starts with, such as `/api` or
/// `/api/v1`, and the markers that start a path under it. Consumers often
/// keep such a prefix in one base URL and write only the rest at each
/// request (`get('/articles')` for `/api/articles`).
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Base {
    /// The prefix, in canonical form: `/api`.
    pub prefix: String,
    /// `/<segment>/` of each segment a path has right after the prefix,
    /// sorted and unique: `/articles/` for `/api/articles/{slug}`.
    pub markers: Vec<String>,
}

/// The bases of one document's canonical `paths`: each leading run of the
/// fixed segments all of them share, with the segments found after it. A
/// prefix that is itself one of the paths is no base, since naming it is
/// then also how that path is called; and a path's parameter is no marker.
pub fn document_bases<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<Base> {
    let paths: Vec<Vec<&str>> = paths
        .into_iter()
        .map(|path| path.split('/').filter(|part| !part.is_empty()).collect())
        .collect();
    let Some(first) = paths.first() else {
        return Vec::new();
    };
    let shared = first
        .iter()
        .enumerate()
        .take_while(|(at, segment)| {
            **segment != "{}" && paths.iter().all(|path| path.get(*at) == Some(*segment))
        })
        .count();
    let mut bases = Vec::new();
    for length in 1..=shared {
        if paths.iter().any(|path| path.len() == length) {
            continue;
        }
        let mut markers: Vec<String> = paths
            .iter()
            .filter_map(|path| path.get(length))
            .filter(|segment| !segment.starts_with('{'))
            .map(|segment| format!("/{segment}/"))
            .collect();
        markers.sort();
        markers.dedup();
        if !markers.is_empty() {
            bases.push(Base {
                prefix: format!("/{}", first[..length].join("/")),
                markers,
            });
        }
    }
    bases
}

/// The bases of several documents, each given as its canonical paths: one
/// for each prefix, with the segments found after it in any of them.
/// Sorted by prefix.
pub fn bases_of_documents<'a, D>(documents: impl IntoIterator<Item = D>) -> Vec<Base>
where
    D: IntoIterator<Item = &'a str>,
{
    let mut markers: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
        std::collections::BTreeMap::new();
    for paths in documents {
        for base in document_bases(paths) {
            markers.entry(base.prefix).or_default().extend(base.markers);
        }
    }
    markers
        .into_iter()
        .map(|(prefix, markers)| Base {
            prefix,
            markers: markers.into_iter().collect(),
        })
        .collect()
}

/// Whether `raw` names the base `prefix`: a URL or a path that ends with
/// it, as a base URL does (`https://api.example.com/api`, `/api/`), or
/// goes on only with what is computed (`` `${HOST}/api${path}` ``).
pub fn names_base(raw: &str, prefix: &str) -> bool {
    let Some(start) = marker_start(raw, &[format!("{prefix}/")], Hosts::Any) else {
        return false;
    };
    let rest = &raw[start + prefix.len()..];
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    rest.is_empty() || rest.starts_with(['$', '{', '%'])
}

/// The canonical path `raw` is under `base`, if it is written from one of
/// the base's markers: `/api/articles/{}` for `/articles/${slug}` under
/// `/api`. What comes before the marker is nothing or a substitution
/// (`${BASE}/articles`); a URL with its own host names its own base.
pub fn path_under_base(raw: &str, base: &Base) -> Option<String> {
    if raw.contains("://") {
        return None;
    }
    let start = marker_start(raw, &base.markers, Hosts::Any)?;
    let before = &raw[..start];
    let is_computed = before.ends_with('}') || before.ends_with("%s");
    if !before.is_empty() && !is_computed {
        return None;
    }
    let rest = normalize(&raw[start..]);
    Some(format!("{}{rest}", base.prefix))
}

/// Whether `raw` contains one of the markers, after no host or one of
/// `own_hosts`.
pub fn has_marker(raw: &str, markers: &[String], own_hosts: &[String]) -> bool {
    marker_start(raw, markers, Hosts::Own(own_hosts)).is_some()
}

/// The canonical form of a path in a string that may or may not be one,
/// such as a consumer's literal: from its first marker on, so `${BASE}` or
/// a scheme and one of `own_hosts` before it is dropped. `None` without a
/// marker, or after another host.
pub fn canonical_path(raw: &str, markers: &[String], own_hosts: &[String]) -> Option<String> {
    let start = marker_start(raw, markers, Hosts::Own(own_hosts))?;
    Some(normalize(&raw[start..]))
}

/// The canonical form of a path known to be one, such as a spec's or a
/// route's: `/collections/{name}`, or a full URL. `None` if it is neither.
pub fn canonical_route(raw: &str) -> Option<String> {
    if let Some((_, after_scheme)) = raw.split_once("://") {
        let path = after_scheme
            .find('/')
            .map_or("/", |start| &after_scheme[start..]);
        return Some(normalize(path));
    }
    raw.starts_with('/').then(|| normalize(raw))
}

/// Parameters as `{}`, without a query, a fragment, text after the path or
/// a trailing slash.
fn normalize(path: &str) -> String {
    let path = path
        .split(|c: char| c == '?' || c == '#' || c.is_whitespace())
        .next()
        .unwrap_or(path);
    let segments: Vec<&str> = path
        .split('/')
        .skip(1)
        .filter(|segment| !segment.is_empty())
        .map(|segment| if is_parameter(segment) { "{}" } else { segment })
        .collect();
    format!("/{}", segments.join("/"))
}

/// An HTTP method in upper case, or `*` when unknown.
pub fn canonical_method(raw: &str) -> String {
    let upper = raw.trim().to_ascii_uppercase();
    let known = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
    if known.contains(&upper.as_str()) {
        upper
    } else {
        "*".to_owned()
    }
}

/// The method written just before a path, as in `PATCH /v1/users/{id}` in
/// documentation or a log line, or `None` if the word before it is not one.
pub fn method_before_path(raw: &str, markers: &[String], own_hosts: &[String]) -> Option<String> {
    let start = marker_start(raw, markers, Hosts::Own(own_hosts))?;
    let before = raw[..start].trim_end_matches(|c: char| !c.is_whitespace());
    let word = before.split_whitespace().next_back()?;
    let method = canonical_method(word);
    (method != "*").then_some(method)
}

/// `{id}`, `${id}`, `:id`, `[id]`, a `%s` format verb, or a segment that is
/// wholly a template substitution. A segment mixing text and a parameter
/// (`v${n}`) counts too.
fn is_parameter(segment: &str) -> bool {
    segment.starts_with('{')
        || segment.starts_with(':')
        || segment.starts_with('[')
        || segment.starts_with('%')
        || segment.contains("${")
}

/// Whether a file is a test, by the naming conventions of the languages
/// Lemma reads: tests are not part of what a service serves or a consumer
/// calls.
pub fn is_test_file(path: &str) -> bool {
    // From the root, so a `tests` directory there is one too.
    let lower = format!("/{}", path.to_ascii_lowercase());
    lower.ends_with("_test.go")
        || lower.ends_with("_test.py")
        || lower.contains("/test/")
        || lower.contains("/tests/")
        || lower.contains("__tests__")
        || lower.contains(".test.")
        || lower.contains(".spec.")
        || lower.contains("/test_")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn markers() -> Vec<String> {
        path_markers(["/v1/users/{id}", "/v1/orders", "/health"])
    }

    /// The host the services' documents name.
    fn own() -> Vec<String> {
        vec!["api.example.com".to_owned()]
    }

    #[test]
    fn a_url_of_another_host_is_no_path_of_the_services() {
        let theirs = [
            "https://api.example.com/v1/users",
            "https://API.example.com/v1/users",
            "https://${HOST}/v1/users",
            "https://${tenant}.example.com/v1/users",
            "http://%s/v1/users",
        ];
        let others = [
            "https://slack.com/v1/users",
            "https://api.example.com:8443/v1/users",
            "http://localhost:3000/v1/users",
        ];

        for url in theirs {
            let path = canonical_path(url, &markers(), &own());
            assert_eq!(path.as_deref(), Some("/v1/users"), "{url}");
        }
        for url in others {
            assert_eq!(canonical_path(url, &markers(), &own()), None, "{url}");
            assert!(!has_marker(url, &markers(), &own()), "{url}");
        }
        assert_eq!(
            canonical_path("https://api.example.com/v1/users", &markers(), &[]),
            None
        );
    }

    #[test]
    fn a_base_is_named_by_a_url_of_any_host() {
        assert!(names_base("https://staging.example.net/v1", "/v1"));
        assert!(names_base("http://localhost:3000/v1/", "/v1"));
    }

    #[test]
    fn a_tests_directory_is_test_code_at_the_root_as_below_it() {
        assert!(is_test_file("tests/api/utils/orders.ts"));
        assert!(is_test_file("apps/web/tests/login.ts"));
        assert!(is_test_file("test_orders.py"));
        assert!(!is_test_file("contests/api.ts"));
        assert!(!is_test_file("src/latest/api.ts"));
    }

    #[test]
    fn markers_are_the_leading_segments_services_serve() {
        assert_eq!(markers(), ["/health/", "/v1/"]);
    }

    #[test]
    fn a_marker_inside_another_path_is_not_a_request() {
        let markers = vec!["/internal/".to_owned(), "/v1/".to_owned()];

        assert_eq!(
            canonical_path("@/src/common/lib/internal/logger", &markers, &own()),
            None
        );
        assert_eq!(canonical_path("kb/internal/", &markers, &own()), None);
        assert_eq!(
            canonical_path("https://api.example.com/v1/users", &markers, &own()).as_deref(),
            Some("/v1/users")
        );
        assert_eq!(
            canonical_path("{WORKER_BASE_URL}/internal/x", &markers, &own()).as_deref(),
            Some("/internal/x")
        );
    }

    #[test]
    fn strings_are_paths_only_with_a_marker() {
        assert_eq!(
            canonical_path("${BASE_URL}/v1/users/${id}", &markers(), &own()).as_deref(),
            Some("/v1/users/{}")
        );
        assert_eq!(canonical_path("/static/logo.svg", &markers(), &own()), None);
        assert_eq!(canonical_path("/v1/users", &[], &own()), None);
    }

    #[test]
    fn a_documents_bases_are_the_prefixes_all_its_paths_share() {
        let bases = document_bases(["/api/v1/users", "/api/v1/users/{}", "/api/v1/orders"]);

        assert_eq!(
            bases,
            [
                Base {
                    prefix: "/api".to_owned(),
                    markers: vec!["/v1/".to_owned()],
                },
                Base {
                    prefix: "/api/v1".to_owned(),
                    markers: vec!["/orders/".to_owned(), "/users/".to_owned()],
                },
            ]
        );
    }

    #[test]
    fn a_prefix_that_is_a_path_or_leads_only_to_parameters_is_no_base() {
        assert_eq!(document_bases(["/users", "/orders"]), []);
        assert_eq!(document_bases(["/articles", "/articles/feed"]), []);
        assert_eq!(document_bases(["/files/{}", "/files/{}/parts"]), []);
    }

    #[test]
    fn a_base_is_named_by_a_url_or_path_ending_with_it() {
        let named = [
            "https://api.example.com/api",
            "https://api.example.com/api/",
            "/api",
            "${HOST}/api",
            "https://api.example.com/api${request.url}",
        ];
        let other = ["https://api.example.com/api/users", "/apis", "docs/api"];

        assert!(named.iter().all(|raw| names_base(raw, "/api")));
        assert!(!other.iter().any(|raw| names_base(raw, "/api")));
    }

    #[test]
    fn a_path_under_a_base_is_written_from_one_of_its_markers() {
        let base = Base {
            prefix: "/api".to_owned(),
            markers: vec!["/articles/".to_owned()],
        };

        assert_eq!(
            path_under_base("/articles/${slug}/comments", &base).as_deref(),
            Some("/api/articles/{}/comments")
        );
        assert_eq!(
            path_under_base("${BASE}/articles?limit=10", &base).as_deref(),
            Some("/api/articles")
        );
        assert_eq!(
            path_under_base("https://other.example/articles", &base),
            None
        );
        assert_eq!(path_under_base("/blog/articles", &base), None);
        assert_eq!(path_under_base("/tags", &base), None);
    }

    #[test]
    fn routes_and_urls_need_no_marker() {
        assert_eq!(
            canonical_route("/collections/{collection_name}/points").as_deref(),
            Some("/collections/{}/points")
        );
        assert_eq!(
            canonical_route("https://api.example.com/v1/users/:id/").as_deref(),
            Some("/v1/users/{}")
        );
        assert_eq!(canonical_route("collections"), None);
    }

    #[test]
    fn a_method_written_before_a_path_is_found() {
        let documented = "PATCH /v1/users/{user_id}\n\n{ \"x\": 1 }";
        let full_url = "GET https://api.example.com/v1/users";

        assert_eq!(
            method_before_path(documented, &markers(), &own()).as_deref(),
            Some("PATCH")
        );
        assert_eq!(
            method_before_path(full_url, &markers(), &own()).as_deref(),
            Some("GET")
        );
        assert_eq!(
            method_before_path("${BASE}/v1/users", &markers(), &own()),
            None
        );
        assert_eq!(
            canonical_path(documented, &markers(), &own()).as_deref(),
            Some("/v1/users/{}")
        );
    }

    #[test]
    fn parameter_styles_become_one_placeholder() {
        let forms = [
            "/v1/users/{user_id}",
            "${BASE}/v1/users/${id}",
            "https://api.example.com/v1/users/:id/",
            "/v1/users/[userId]?expand=true",
            "%s/v1/users/%s",
        ];

        let canonical: Vec<_> = forms
            .iter()
            .map(|form| canonical_path(form, &markers(), &own()))
            .collect();

        assert!(
            canonical
                .iter()
                .all(|path| path.as_deref() == Some("/v1/users/{}"))
        );
    }
}

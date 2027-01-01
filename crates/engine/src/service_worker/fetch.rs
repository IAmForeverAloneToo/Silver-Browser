//! Handle Fetch for a document's requests (M39 step 5, Service Workers
//! "Handle Fetch"): a request made for a client whose controller's
//! active version listens for `fetch` is given to that version as a
//! `FetchEvent`; what it answers is checked as the standard checks it and
//! taken for the response, a network error, or, when it gave none, the
//! network's. Requests a version makes itself go past this: its fetcher
//! is not one of these.

use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use devtools::Json;
use net::{
    AddressSpace, Delivery, HeaderList, Mode, NetworkError, Redirect, Request, Response,
    ResponseType, Url,
};

use super::{Responded, WeakServiceWorkers};
use crate::loader::Fetcher;

/// How long a fetch waits for a version's answer: an event's limit, and
/// the time to hear that it ended by it.
const WAIT: Duration = Duration::from_secs(310);

/// A fetcher that gives a controlled client's requests to its service
/// worker first.
pub(crate) struct Intercepting {
    pub(crate) inner: Arc<dyn Fetcher>,
    pub(crate) workers: WeakServiceWorkers,
}

/// The most redirects of a version's that are followed: Fetch's.
const MAX_REDIRECTS: usize = 20;

impl Intercepting {
    /// The version's answer to `request`, its redirects followed through
    /// it in turn; none for the network.
    pub(crate) fn answer(
        &self,
        request: &Request,
        hops: usize,
    ) -> Option<Result<Response, NetworkError>> {
        let answer = handle_fetch(&self.workers, request)?;
        Some(match answer {
            Ok(response)
                if matches!(response.status, 301 | 302 | 303 | 307 | 308)
                    && request.redirect == Redirect::Follow =>
            {
                self.follow(request, response, hops)
            }
            other => other,
        })
    }

    /// Fetch's HTTP-redirect fetch of a version's redirect: the request
    /// again at its `Location`, as the network's own redirects go on,
    /// through the version again.
    fn follow(
        &self,
        request: &Request,
        response: Response,
        hops: usize,
    ) -> Result<Response, NetworkError> {
        let Some(next) = net::redirected(request, &response)? else {
            return Ok(response);
        };
        if hops >= MAX_REDIRECTS {
            return Err(NetworkError::RedirectLimit);
        }
        let mut result = match self.answer(&next, hops + 1) {
            Some(result) => result?,
            None => self.inner.fetch(&next)?,
        };
        let mut urls = vec![request.url.clone()];
        urls.append(&mut result.url_list);
        result.url_list = urls;
        Ok(result)
    }
}

impl Fetcher for Intercepting {
    fn fetch(&self, request: &Request) -> Result<Response, NetworkError> {
        match self.answer(request, 0) {
            Some(answer) => net::sri::held(&request.integrity, answer),
            None => self.inner.fetch(request),
        }
    }

    fn fetch_streaming(
        &self,
        request: &Request,
        deliver: &mut dyn FnMut(Delivery<'_>),
    ) -> Result<Response, NetworkError> {
        match self.answer(request, 0) {
            Some(Ok(mut response)) => {
                let body = std::mem::take(&mut response.body);
                deliver(Delivery::Head(&response));
                deliver(Delivery::Body(&body));
                Ok(response)
            }
            Some(Err(error)) => Err(error),
            None => self.inner.fetch_streaming(request, deliver),
        }
    }

    /// A WebSocket's handshake is no fetch a service worker sees.
    fn open_socket(
        &self,
        request: &Request,
        protocols: &[String],
        events: crate::loader::SocketEvents,
    ) -> Result<(net::websocket::Agreed, Box<dyn crate::loader::SocketHandle>), String> {
        self.inner.open_socket(request, protocols, events)
    }
}

/// Handle Fetch: the controlling version's answer to `request`, or none
/// for the network.
pub(crate) fn handle_fetch(
    workers: &WeakServiceWorkers,
    request: &Request,
) -> Option<Result<Response, NetworkError>> {
    let workers = workers.upgrade()?;
    let (version, data) = if request.mode == Mode::Navigate {
        navigation(&workers, request)?
    } else {
        let id = request.client.as_ref()?;
        let registration = workers.client(id)?.controller?;
        let version = workers.query_any(|registry| {
            let reg = registry.registration(registration)?;
            let v = registry.version(reg.active?)?;
            v.handles("fetch").then_some(v.id)
        })?;
        (version, event_json(request, id, ""))
    };
    let (sender, receiver) = channel();
    workers.fetch_event(
        version,
        data,
        Box::new(move |responded| {
            let _ = sender.send(responded);
        }),
    );
    let began = Instant::now();
    let responded = loop {
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(responded) => break responded,
            Err(RecvTimeoutError::Timeout) if began.elapsed() < WAIT => {
                if request.abort.is_aborted() {
                    return Some(Err(NetworkError::Aborted));
                }
            }
            Err(_) => break Responded::Unanswered,
        }
    };
    match responded {
        Responded::Network => None,
        // What is asked again changes nothing at the server, or it is not
        // asked again: the version may have sent a form's body already.
        Responded::Unanswered if request.method.is_safe() => None,
        Responded::Unanswered => Some(Err(NetworkError::Refused(
            "the service worker stopped before it answered".to_owned(),
        ))),
        Responded::Failed => Some(Err(NetworkError::Refused(
            "the service worker answered with a network error".to_owned(),
        ))),
        Responded::Given(mut response) => {
            // The page made of it is where the worker's script came from:
            // taken for public, a page of this machine's or the local
            // network's own server waited for leave to ask it for
            // anything.
            let script = workers.query_any(|registry| {
                let version = registry.version(version)?;
                Some((version.script.clone(), version.space))
            });
            response.address_space = Some(space_of(&response, script));
            Some(checked(request, *response))
        }
    }
}

/// A navigation's version and its FetchEvent (M39 step 6): the
/// registration of its URL's storage key whose scope is the longest
/// prefix of it, its active version listening for fetch; its
/// resultingClientId the document's to be, its clientId the document
/// that started it, if one did. A registration found stale is checked
/// for an update (Soft Update).
fn navigation(workers: &super::ServiceWorkers, request: &Request) -> Option<(u64, String)> {
    let origin = request.url.origin();
    if origin.is_opaque()
        || !matches!(request.url.scheme(), "http" | "https")
        || !request.url.is_potentially_trustworthy()
    {
        return None;
    }
    // Its storage key: its frame's place, and its own origin's against
    // the top's.
    let partition = request.partition.clone().map(|frame| net::Partition {
        cross_site: frame.cross_site || !frame.top.same_site(&origin),
        top: frame.top,
    });
    let key = crate::storage::AreaKey { origin, partition }.serialization();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let (registration, version, stale) = workers.query(&key, |registry| {
        let id = registry.matching(&key, &request.url)?;
        let reg = registry.registration(id)?;
        let v = registry.version(reg.active?)?;
        let stale = reg
            .last_check
            .is_some_and(|at| now.saturating_sub(at) > super::STALE_AFTER);
        Some((id, v.handles("fetch").then_some(v.id), stale))
    })?;
    if stale {
        workers.soft_update(registration);
    }
    let reserved = request
        .reserved_client
        .clone()
        .unwrap_or_else(super::new_client_id);
    let source = request.client.as_deref().unwrap_or_default();
    Some((version?, event_json(request, source, &reserved)))
}

/// A request as a `FetchEvent` reads it, with its client's ids.
pub(crate) fn event_json(request: &Request, client: &str, resulting: &str) -> String {
    let headers: Vec<Json> = request
        .headers
        .iter()
        .map(|(name, value)| {
            Json::Array(vec![
                Json::from(String::from_utf8_lossy(name).into_owned()),
                Json::from(String::from_utf8_lossy(value).into_owned()),
            ])
        })
        .collect();
    let body = request.body.as_ref().map_or(Json::Null, |body| {
        Json::Array(body.iter().map(|b| Json::from(u32::from(*b))).collect())
    });
    let referrer = match &request.referrer {
        net::Referrer::Url(url) => url.to_string(),
        net::Referrer::None => String::new(),
        net::Referrer::Client => request
            .initiator
            .as_ref()
            .map(|initiator| initiator.url.to_string())
            .unwrap_or_default(),
    };
    Json::object([
        (
            "request",
            Json::object([
                ("url", Json::from(request.url.as_str())),
                ("method", Json::from(request.method.as_str())),
                ("headers", Json::Array(headers)),
                ("mode", Json::from(request.mode.name())),
                (
                    "credentials",
                    Json::from(match request.credentials {
                        net::Credentials::Omit => "omit",
                        net::Credentials::SameOrigin => "same-origin",
                        net::Credentials::Include => "include",
                    }),
                ),
                (
                    "cache",
                    Json::from(match request.cache {
                        net::CacheMode::Default => "default",
                        net::CacheMode::NoStore => "no-store",
                        net::CacheMode::Reload => "reload",
                        net::CacheMode::NoCache => "no-cache",
                        net::CacheMode::ForceCache => "force-cache",
                        net::CacheMode::OnlyIfCached => "only-if-cached",
                    }),
                ),
                (
                    "redirect",
                    Json::from(match request.redirect {
                        Redirect::Follow => "follow",
                        Redirect::Error => "error",
                        Redirect::Manual => "manual",
                    }),
                ),
                (
                    "destination",
                    Json::from(match request.destination {
                        net::Destination::Empty | net::Destination::Report => "",
                        other => other.name(),
                    }),
                ),
                ("referrer", Json::from(referrer)),
                ("integrity", Json::from(request.integrity.as_str())),
                ("body", body),
            ]),
        ),
        ("clientId", Json::from(client)),
        ("resultingClientId", Json::from(resulting)),
    ])
    .write()
}

/// The address space of `response`, which the version of `script` gave,
/// with the space that came from, as the browser recorded it. The
/// version's word only makes it more public, as where its script came from
/// is not known of every one. One kept in a cache says nothing of where it
/// came from: it is the script's if its server is, else public.
fn space_of(response: &Response, script: Option<(Url, Option<AddressSpace>)>) -> AddressSpace {
    let Some((script, Some(space))) = script else {
        return AddressSpace::Public;
    };
    let own = (response.url_list.last()).is_none_or(|url| url.origin() == script.origin());
    match response.address_space {
        Some(said) => said.max(space),
        None if own => space,
        None => AddressSpace::Public,
    }
}

/// The response a version gave, as `respondWith` sent it: its head as
/// JSON, its body's bytes apart. None for one that does not read.
///
/// Its type is the version's word. A lying one wins nothing by it: the
/// bytes come with it from the version's own renderer, whole, never by a
/// number the browser would fill in from what it fetched.
pub(crate) fn given(head: &Json, body: Vec<u8>) -> Option<Response> {
    let response_type = match head.get("type").and_then(Json::as_str)? {
        "basic" | "default" => ResponseType::Basic,
        "cors" => ResponseType::Cors,
        "opaque" => ResponseType::Opaque,
        "opaqueredirect" => ResponseType::OpaqueRedirect,
        _ => return None,
    };
    let mut headers = HeaderList::new();
    for pair in head.get("headers").and_then(Json::as_array)? {
        let pair = pair.as_array()?;
        headers.append(
            pair.first()?.as_str()?.as_bytes(),
            pair.get(1)?.as_str()?.as_bytes(),
        );
    }
    let url_list = head
        .get("urls")
        .and_then(Json::as_array)?
        .iter()
        .filter_map(|url| Url::parse(url.as_str()?).ok())
        .collect();
    Some(Response {
        url_list,
        status: u16::try_from(head.get("status").and_then(Json::as_u64)?).ok()?,
        status_message: head
            .get("statusText")
            .and_then(Json::as_str)
            .unwrap_or_default()
            .as_bytes()
            .to_vec(),
        mime_type: net::mime::extract_mime_type(&headers),
        headers,
        body,
        address_space: match head.get("space").and_then(Json::as_str) {
            Some("loopback") => Some(AddressSpace::Loopback),
            Some("local") => Some(AddressSpace::Local),
            Some("public") => Some(AddressSpace::Public),
            _ => None,
        },
        response_type,
        cors_exposed: Vec::new(),
        protocol: None,
    })
}

/// Handle Fetch's checks of a version's response for `request`: an opaque
/// one for a request not in no-cors mode, an opaque redirect for one not
/// in manual redirect mode, a CORS one for a same-origin request, one
/// redirected on its way for a request that follows no redirect, are
/// network errors. A response made by script has the request's URL. So has
/// a page load's, whatever its version fetched: its page is at the address
/// asked for. But a version's copy of a page load follows redirects, which
/// are to be the browser's: one that went from the address asked for to
/// another of its origin is at that, where its page's relative URLs lead
/// from, and one that left the origin on its way is a network error. Its
/// type is what its headers say.
fn checked(request: &Request, mut response: Response) -> Result<Response, NetworkError> {
    let page_load = request.mode == Mode::Navigate;
    let redirected = response.url_list.len() > 1;
    let refused = match response.response_type {
        _ if redirected && page_load => {
            let origin = request.url.origin();
            (response.url_list.iter()).any(|url| url.origin() != origin)
        }
        _ if redirected && request.redirect != Redirect::Follow => true,
        ResponseType::Opaque => request.mode != Mode::NoCors,
        ResponseType::OpaqueRedirect => request.redirect != Redirect::Manual,
        ResponseType::Cors => request.mode == Mode::SameOrigin,
        ResponseType::Basic => false,
    };
    if refused {
        return Err(NetworkError::Refused(
            "the service worker's response is not one the request may have".to_owned(),
        ));
    }
    let whole = |url: &Url| url.with_fragment(None);
    let begins = (response.url_list.first()).is_some_and(|url| whole(url) == whole(&request.url));
    if response.url_list.is_empty() || (page_load && !(redirected && begins)) {
        response.url_list = vec![request.url.clone()];
    }
    response.mime_type = net::mime::extract_mime_type(&response.headers);
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_at_the_address_its_request_may_have() {
        let url = |text: &str| Url::parse(text).expect("a URL");
        let asked = url("http://a.test/asked");
        let at = |mode, redirect, urls: &[&str]| {
            let urls = urls.iter().map(|&at| Json::from(at)).collect();
            let head = Json::object([
                ("type", Json::from("cors")),
                ("headers", Json::Array(Vec::new())),
                ("urls", Json::Array(urls)),
                ("status", Json::from(200_u64)),
            ]);
            let mut request = Request::get(asked.clone(), net::Destination::Empty);
            request.mode = mode;
            request.redirect = redirect;
            let response = given(&head, Vec::new()).expect("read");
            let taken = checked(&request, response).ok()?;
            Some(
                taken
                    .url_list
                    .iter()
                    .map(Url::to_string)
                    .collect::<Vec<_>>(),
            )
        };
        let (other, moved) = (["http://b.test/x"], ["http://a.test/1", "http://b.test/2"]);
        let stayed = ["http://a.test/asked", "http://a.test/asked/"];
        let within = ["http://a.test/1", "http://a.test/2"];
        let back = ["http://a.test/asked", "http://b.test/1", "http://a.test/2"];
        let kept = |urls: &[&str]| Some(urls.iter().map(|&url| url.to_owned()).collect());
        let own = kept(&["http://a.test/asked"]);
        for redirect in [Redirect::Follow, Redirect::Manual] {
            assert_eq!(at(Mode::Navigate, redirect, &other), own);
            assert_eq!(at(Mode::Navigate, redirect, &[]), own);
            assert_eq!(at(Mode::Navigate, redirect, &moved), None);
            assert_eq!(at(Mode::Navigate, redirect, &back), None);
            assert_eq!(at(Mode::Navigate, redirect, &stayed), kept(&stayed));
            assert_eq!(at(Mode::Navigate, redirect, &within), own);
            assert_eq!(at(Mode::Cors, redirect, &other), kept(&other));
            assert_eq!(at(Mode::Cors, redirect, &[]), own);
        }
        assert_eq!(at(Mode::Cors, Redirect::Follow, &moved), kept(&moved));
        assert_eq!(at(Mode::Cors, Redirect::Manual, &moved), None);
        assert_eq!(at(Mode::Cors, Redirect::Error, &moved), None);
    }

    #[test]
    fn an_answer_is_of_the_type_its_headers_say() {
        let head =
            r#"{"type":"basic","headers":[["Content-Type","text/plain"]],"urls":[],"status":200}"#;
        let mut answer = given(&Json::parse(head).expect("JSON"), Vec::new()).expect("read");
        answer.mime_type = net::MimeType::parse("text/html");
        let request = Request::get(
            Url::parse("http://a.test/").expect("a URL"),
            net::Destination::Empty,
        );
        let taken = checked(&request, answer).expect("taken");
        assert_eq!(taken.mime_type.expect("a type").essence(), "text/plain");
    }

    #[test]
    fn an_answer_is_as_public_as_what_is_known_of_it_says() {
        use AddressSpace::{Local, Loopback, Public};
        let url = |text: &str| Url::parse(text).expect("a URL");
        let space = |urls: &[&str], said: Option<&str>, script| {
            let said = said.map_or(Json::Null, Json::from);
            let urls = urls.iter().map(|&at| Json::from(at)).collect();
            let head = Json::object([
                ("type", Json::from("basic")),
                ("headers", Json::Array(Vec::new())),
                ("urls", Json::Array(urls)),
                ("status", Json::from(200_u64)),
                ("space", said),
            ]);
            let response = given(&head, Vec::new()).expect("read");
            space_of(&response, Some((url("http://a.test/sw.js"), script)))
        };
        let own = ["http://a.test/x"];
        // The more public of the two.
        assert_eq!(space(&own, Some("loopback"), Some(Local)), Local);
        assert_eq!(space(&own, Some("local"), Some(Local)), Local);
        assert_eq!(space(&own, Some("public"), Some(Loopback)), Public);
        assert_eq!(space(&own, Some("local"), Some(Public)), Public);
        // One that says nothing: a script's or its own server's.
        assert_eq!(space(&[], None, Some(Local)), Local);
        assert_eq!(space(&own, None, Some(Loopback)), Loopback);
        assert_eq!(space(&own, Some("elsewhere"), Some(Local)), Local);
        let other = ["http://a.test/x", "http://b.test/x"];
        assert_eq!(space(&other, None, Some(Loopback)), Public);
        // Where the script came from is not known, nor is the version.
        assert_eq!(space(&own, Some("loopback"), None), Public);
        let made = given(
            &Json::parse(r#"{"type":"default","headers":[],"urls":[],"status":200}"#)
                .expect("JSON"),
            Vec::new(),
        );
        assert_eq!(space_of(&made.expect("read"), None), Public);
    }
}

//! What an engine in one process, a test's, holds its requests to: what
//! the browser takes of a renderer. A request that is not such fails the
//! test, where in the browser it would end the page's renderer.

use net::{Destination, Request, Url};

use super::Network;

fn of_a_page(url: &str) -> Request {
    let mut request = Request::get(Url::parse(url).expect("a URL"), Destination::Empty);
    request.origin = Some(request.url.origin());
    request
}

#[test]
#[should_panic(expected = "the browser would end this page's renderer for GET data:,x: a lie")]
fn a_network_that_refused_a_request_fails_its_test() {
    let network = Network::new();
    network
        .refused
        .0
        .lock()
        .expect("ours")
        .push("GET data:,x: a lie".into());
}

#[test]
fn a_request_the_browser_takes_not_is_refused_in_one_process_too() {
    let mut network = Network::new();
    let mut frame = network.for_frame();
    let mut lie = of_a_page("http://a.test/");
    lie.initiator = Some(net::Initiator {
        url: Url::parse("about:blank").expect("a URL"),
        address_space: net::AddressSpace::Public,
        origin: lie.url.origin(),
        refers: true,
    });
    assert!(network.client().fetch(&lie).is_err());
    assert!(
        frame
            .client()
            .fetch_streaming(&of_a_page("data:,x"), &mut |_| {})
            .is_err()
    );
    let refused = std::mem::take(&mut *network.refused.0.lock().expect("ours"));
    assert_eq!(refused.len(), 2, "{refused:?}");
    assert!(refused[0].contains("not of its origin"), "{refused:?}");
    // What it takes is fetched.
    let taken = network
        .client()
        .fetch(&of_a_page("data:,x"))
        .expect("fetched");
    assert_eq!(taken.body, b"x");
}

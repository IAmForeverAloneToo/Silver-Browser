//! The hosts' zooms as a tab's renderers are told them (G281).
//!
//! A renderer hears the zoom of a host alone whose page it is given, and
//! before the page: ahead of the response that makes the document, so
//! that its first script already reads the zoomed viewport. Both the
//! thread of a fetch and the tab tell it, each reading the zoom and
//! sending it under one lock: what a renderer hears last is the zoom as
//! it is.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use net::Url;

use crate::ipc::{Sender, ToRenderer};
use crate::zoom::{MAX_ZOOMS, Zoom, Zooms, key_of};

/// What each renderer of a tab was told.
pub(super) struct ZoomsTold {
    zooms: Arc<Mutex<Zooms>>,
    renderers: Mutex<HashMap<u32, Told>>,
}

struct Told {
    to: Sender<ToRenderer>,
    /// The hosts whose pages it was given, and the zoom it has for each,
    /// the first given first; one it was not told of is at
    /// [`Zoom::ACTUAL`] there.
    given: Vec<(String, Zoom)>,
}

impl ZoomsTold {
    pub(super) fn new(zooms: Arc<Mutex<Zooms>>) -> Arc<ZoomsTold> {
        Arc::new(ZoomsTold {
            zooms,
            renderers: Mutex::default(),
        })
    }

    fn renderers(&self) -> std::sync::MutexGuard<'_, HashMap<u32, Told>> {
        self.renderers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn zoom(&self, key: &str) -> Zoom {
        self.zooms
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
    }

    /// Renderer `number` started, and hears through `to`.
    pub(super) fn started(&self, number: u32, to: Sender<ToRenderer>) {
        let given = Vec::new();
        self.renderers().insert(number, Told { to, given });
    }

    /// Renderer `number` is gone.
    pub(super) fn gone(&self, number: u32) {
        self.renderers().remove(&number);
    }

    /// Renderer `number` is about to be given the page at `url`.
    pub(super) fn page(&self, number: u32, url: &Url) {
        let key = key_of(url);
        let mut renderers = self.renderers();
        let Some(told) = renderers.get_mut(&number) else {
            return;
        };
        let zoom = self.zoom(&key);
        let at = match told.given.iter().position(|(given, _)| *given == key) {
            Some(at) => at,
            None => {
                // The renderer keeps as many: past them it forgets the
                // one told longest ago, which a page of it is told anew.
                if told.given.len() >= MAX_ZOOMS {
                    told.given.remove(0);
                }
                told.given.push((key, Zoom::ACTUAL));
                told.given.len() - 1
            }
        };
        told.say(at, zoom);
    }

    /// The zoom of the page at `url` renderer `number` says it shows. Its
    /// word is good for a host whose page it was given alone: else a
    /// compromised one would ask which hosts the user zoomed.
    pub(super) fn of(&self, number: u32, url: &Url) -> Zoom {
        let key = key_of(url);
        let given = self
            .renderers()
            .get(&number)
            .is_some_and(|told| told.given.iter().any(|(given, _)| *given == key));
        match given {
            true => self.zoom(&key),
            false => Zoom::ACTUAL,
        }
    }

    /// The zooms changed: every renderer hears of those of its hosts.
    pub(super) fn changed(&self) {
        for told in self.renderers().values_mut() {
            for at in 0..told.given.len() {
                let zoom = self.zoom(&told.given[at].0);
                told.say(at, zoom);
            }
        }
    }
}

impl Told {
    /// Tells the renderer that the host at `at` is at `zoom`, unless it
    /// has it so.
    fn say(&mut self, at: usize, zoom: Zoom) {
        let (host, had) = &mut self.given[at];
        if *had == zoom {
            return;
        }
        *had = zoom;
        // A renderer gone is told nothing.
        let _ = self.to.send(&ToRenderer::Zoom {
            host: host.clone(),
            percent: zoom.percent(),
        });
    }
}

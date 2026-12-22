// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A remote store whose reads are copied into the local files and served from them while it is
//! away, as the Python server's `store.MirroredStore` keeps one, with the bookkeeping of its
//! `store` module (what `changed` has seen) and of `persistence` (the tag each object was read
//! at, which a write is conditional on).
//!
//! A read of an object the last listing showed unchanged since it was mirrored is served from
//! the mirror, so reloading many objects costs one listing. After a failure the remote store is
//! left alone for [`RETRY`], so a store that is away does not hold up every read.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use super::remote::Remote;
use super::{Failed, FileStore};
use crate::settings::Settings;

/// How long a store that failed is left alone.
const RETRY: Duration = Duration::from_secs(10);
/// How long a listing's tag of a mirrored object is taken as current.
const FRESH: Duration = Duration::from_secs(5);
/// How long a listing is reused.
const LISTED: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Kept {
    reachable: bool,
    retry_at: Option<Instant>,
    listed: HashMap<String, (Instant, Map<String, Value>)>,
    tags: HashMap<String, (String, Instant)>,
    mirrored: HashMap<String, String>,
    stale: HashSet<String>,
    /// What `changed` saw of each object, and what this node read and wrote.
    seen: HashMap<String, String>,
    primed: bool,
    /// The tag each object was last read at, which a write of it is conditional on.
    read_tags: HashMap<String, String>,
    /// The writes no answer came to, any of which may have landed.
    unanswered: HashMap<String, Unanswered>,
}

/// Writes of one object that ended without the store's answer.
struct Unanswered {
    /// The tag they were conditional on; none where the object was not to exist.
    known: Option<String>,
    /// The SHA-256 of what each would have written.
    contents: HashSet<Vec<u8>>,
}

fn sha256(data: &[u8]) -> Vec<u8> {
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, data)
        .as_ref()
        .to_vec()
}

/// A remote store mirrored into this node's files.
pub struct Mirrored {
    /// The store.
    pub remote: Remote,
    settings: Settings,
    local: FileStore,
    kept: Mutex<Kept>,
}

impl Mirrored {
    /// `remote`, mirrored into the files `settings` name.
    #[must_use]
    pub fn new(remote: Remote, settings: Settings) -> Self {
        Self {
            remote,
            settings,
            local: FileStore::default(),
            kept: Mutex::new(Kept {
                reachable: true,
                ..Kept::default()
            }),
        }
    }

    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The settings whose paths the shared objects are mirrored at.
    #[must_use]
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Take every listing and tag as stale, and a store that failed as ready to be asked again,
    /// as the time passing would.
    #[doc(hidden)]
    pub fn age(&self) {
        let mut kept = self.kept();
        kept.listed.clear();
        kept.tags.clear();
        kept.retry_at = None;
    }

    /// Whether the store answered its last request.
    pub fn reachable(&self) -> bool {
        self.kept().reachable
    }

    fn away(&self, reason: &str) {
        let mut kept = self.kept();
        if kept.reachable {
            log::error!("{reason} Serving the local copy until it answers again.");
        }
        kept.reachable = false;
        kept.retry_at = Some(Instant::now() + RETRY);
    }

    fn resting(&self) -> bool {
        let kept = self.kept();
        !kept.reachable && kept.retry_at.is_some_and(|at| Instant::now() < at)
    }

    /// The mirror's copy of an object under the remote store's own tag for it: with no tag where
    /// it has not seen the remote's, none where it holds no copy, the object noted stale either
    /// way, so `changed` has the node read it anew once the store answers. The mirror's own tag
    /// is never passed off as the remote's, which every later conditional write would then be
    /// refused on.
    fn held(&self, key: &str) -> Option<(Vec<u8>, String)> {
        let held = self.local.get(&self.settings, key);
        let mut kept = self.kept();
        let tag = held.as_ref().and_then(|_| kept.mirrored.get(key).cloned());
        match (held, tag) {
            (Some((data, _)), Some(tag)) => Some((data, tag)),
            (held, _) => {
                kept.stale.insert(key.to_owned());
                held.map(|(data, _)| (data, String::new()))
            }
        }
    }

    /// The objects served from the mirror under no tag of the remote's, forgotten.
    fn take_stale(&self) -> HashSet<String> {
        std::mem::take(&mut self.kept().stale)
    }

    /// Read through to the remote store, falling back to the mirror.
    fn fetch(&self, key: &str) -> Option<(Vec<u8>, String)> {
        if self.resting() {
            return self.held(key);
        }
        {
            let kept = self.kept();
            if let Some((tag, at)) = kept.tags.get(key)
                && kept.mirrored.get(key) == Some(tag)
                && at.elapsed() < FRESH
                && let Some((data, _)) = self.local.get(&self.settings, key)
            {
                return Some((data, tag.clone()));
            }
        }
        let found = match self.remote.get(key) {
            Ok(found) => found,
            Err(Failed::Unavailable(reason)) => {
                self.away(&reason);
                return self.held(key);
            }
            Err(error) => {
                log::warn!("Could not read '{key}': {error}");
                return self.held(key);
            }
        };
        let mut kept = self.kept();
        kept.reachable = true;
        kept.stale.remove(key);
        let mirrored = match &found {
            None => {
                kept.mirrored.remove(key);
                self.local.delete(&self.settings, key, None)
            }
            Some((data, tag)) => {
                kept.mirrored.insert(key.to_owned(), tag.clone());
                self.local
                    .put(&self.settings, key, data, None, false)
                    .map(drop)
            }
        };
        if let Err(error) = mirrored {
            log::warn!("Could not mirror '{key}': {error}");
        }
        found
    }

    /// An object's bytes and tag, noted as seen.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<(Vec<u8>, String)> {
        let found = self.fetch(key);
        if let Some((_, tag)) = &found {
            self.kept().seen.insert(key.to_owned(), tag.clone());
        }
        found
    }

    /// Write to the remote store, then to the mirror, noted as seen.
    ///
    /// # Errors
    ///
    /// [`Failed::Conflict`] where the condition does not hold: what this node holds of the
    /// object is stale.
    pub fn put(
        &self,
        key: &str,
        data: &[u8],
        if_match: Option<&str>,
        if_absent: bool,
    ) -> Result<String, Failed> {
        let tag = match self.remote.put(key, data, if_match, if_absent) {
            Ok(tag) => tag,
            Err(error) => {
                if matches!(error, Failed::Conflict) {
                    let mut kept = self.kept();
                    kept.tags.remove(key);
                    kept.listed.clear();
                }
                return Err(error);
            }
        };
        {
            let mut kept = self.kept();
            kept.reachable = true;
            kept.listed.clear();
            kept.stale.remove(key);
            kept.mirrored.insert(key.to_owned(), tag.clone());
            kept.tags
                .insert(key.to_owned(), (tag.clone(), Instant::now()));
            kept.seen.insert(key.to_owned(), tag.clone());
        }
        self.local.put(&self.settings, key, data, None, false)?;
        Ok(tag)
    }

    /// Delete from the remote store, then from the mirror.
    ///
    /// # Errors
    ///
    /// [`Failed::Conflict`] where `if_match` names another tag.
    pub fn delete(&self, key: &str, if_match: Option<&str>) -> Result<(), Failed> {
        if let Err(error) = self.remote.delete(key, if_match) {
            if matches!(error, Failed::Conflict) {
                // What this node holds of the object is stale: the next read asks the store.
                let mut kept = self.kept();
                kept.tags.remove(key);
                kept.listed.clear();
            }
            return Err(error);
        }
        {
            let mut kept = self.kept();
            kept.reachable = true;
            kept.listed.clear();
            kept.stale.remove(key);
            kept.mirrored.remove(key);
            kept.tags.remove(key);
            kept.seen.remove(key);
        }
        self.local.delete(&self.settings, key, None)
    }

    /// The remote store's listing, or the mirror's while it is away; a listing is reused for a
    /// second.
    #[must_use]
    pub fn list(&self, prefix: &str) -> Map<String, Value> {
        {
            let kept = self.kept();
            if let Some((at, listing)) = kept.listed.get(prefix)
                && at.elapsed() < LISTED
            {
                return listing.clone();
            }
        }
        if self.resting() {
            return self.local.list(&self.settings, prefix);
        }
        let found = match self.remote.list(prefix) {
            Ok(found) => found,
            Err(Failed::Unavailable(reason)) => {
                self.away(&reason);
                return self.local.list(&self.settings, prefix);
            }
            Err(error) => {
                log::warn!("Could not list '{prefix}': {error}");
                return self.local.list(&self.settings, prefix);
            }
        };
        let now = Instant::now();
        let mut kept = self.kept();
        kept.reachable = true;
        kept.listed.insert(prefix.to_owned(), (now, found.clone()));
        kept.tags
            .retain(|key, _| !key.starts_with(prefix) || found.contains_key(key));
        for (key, tag) in &found {
            let tag = tag.as_str().unwrap_or_default().to_owned();
            kept.tags.insert(key.clone(), (tag, now));
        }
        found
    }

    /// The names directly under the `/`-terminated `prefix`, sorted.
    #[must_use]
    pub fn children(&self, prefix: &str) -> Vec<String> {
        let mut names: Vec<String> = self
            .list(prefix)
            .keys()
            .filter_map(|key| key[prefix.len()..].split('/').next())
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// The keys written, replaced, or removed by anyone else since the last call, the remote's
    /// changes copied into the mirror on the way. An object the mirror served while the store
    /// was away, under no tag of the store's, is reported too, however the store holds it now;
    /// the first call reports those alone.
    #[must_use]
    pub fn changed(&self) -> HashSet<String> {
        let mut listing = Map::new();
        for prefix in super::WATCHED {
            listing.extend(self.list(prefix));
        }
        listing.retain(|key, _| {
            !super::UNWATCHED
                .iter()
                .any(|prefix| key.starts_with(prefix))
        });
        if !self.reachable() {
            return HashSet::new();
        }
        let first = {
            let mut kept = self.kept();
            !std::mem::replace(&mut kept.primed, true)
        };
        let stale = self.take_stale();
        let seen = self.kept().seen.clone();
        let differing: HashSet<String> = listing
            .iter()
            .filter(|(key, tag)| seen.get(*key).map(String::as_str) != tag.as_str())
            .map(|(key, _)| key.clone())
            .collect();
        let gone: HashSet<String> = seen
            .keys()
            .filter(|key| !listing.contains_key(*key))
            .cloned()
            .collect();
        for key in differing
            .iter()
            .chain(stale.iter().filter(|key| listing.contains_key(*key)))
        {
            let _ = self.fetch(key);
        }
        for key in &gone {
            let _ = self.local.delete(&self.settings, key, None);
        }
        self.kept().seen = listing
            .iter()
            .map(|(key, tag)| (key.clone(), tag.as_str().unwrap_or_default().to_owned()))
            .collect();
        let mut changed = if first {
            HashSet::new()
        } else {
            differing.into_iter().chain(gone).collect()
        };
        changed.extend(stale);
        changed
    }

    /// Forget the tags `changed` objects were read at, so the next write of each reads it first.
    pub fn forget_reads(&self, keys: &HashSet<String>) {
        let mut kept = self.kept();
        for key in keys {
            kept.read_tags.remove(key);
        }
    }

    /// `persistence.read_bytes` of a shared object: its bytes, its tag kept for the next write.
    #[must_use]
    pub fn read(&self, key: &str) -> Option<Vec<u8>> {
        let found = self.get(key);
        let mut kept = self.kept();
        kept.read_tags.remove(key);
        let (data, tag) = found?;
        if !tag.is_empty() {
            // Past the tag an unanswered write was conditional on, it can land no more.
            if kept
                .unanswered
                .get(key)
                .is_some_and(|writes| writes.known.as_ref() != Some(&tag))
            {
                kept.unanswered.remove(key);
            }
            kept.read_tags.insert(key.to_owned(), tag);
        }
        Some(data)
    }

    /// `persistence.write_bytes` of a shared object, as this node last read it: a failed write
    /// leaves the tag it was read at, so the next one is held to the same version.
    ///
    /// # Errors
    ///
    /// [`Failed::Conflict`] where another node changed it since.
    pub fn write(&self, key: &str, data: &[u8]) -> Result<(), Failed> {
        let known = self.kept().read_tags.get(key).cloned();
        let written = match self.put(key, data, known.as_deref(), known.is_none()) {
            Err(Failed::Conflict) => match self.landed(key, known.as_ref()) {
                Some(tag) => self.put(key, data, Some(&tag), false),
                None => Err(Failed::Conflict),
            },
            written => written,
        };
        let mut kept = self.kept();
        match written {
            Ok(tag) => {
                kept.unanswered.remove(key);
                kept.read_tags.insert(key.to_owned(), tag);
                Ok(())
            }
            Err(error) => {
                if matches!(error, Failed::Unavailable(_)) {
                    let writes =
                        kept.unanswered
                            .entry(key.to_owned())
                            .or_insert_with(|| Unanswered {
                                known: known.clone(),
                                contents: HashSet::new(),
                            });
                    if writes.known != known {
                        writes.known = known;
                        writes.contents.clear();
                    }
                    writes.contents.insert(sha256(data));
                }
                Err(error)
            }
        }
    }

    /// The tag of an object that holds what this node wrote, conditional on `known`, without
    /// hearing back; none where another node wrote what it holds.
    fn landed(&self, key: &str, known: Option<&String>) -> Option<String> {
        if self.kept().unanswered.get(key)?.known.as_ref() != known {
            return None;
        }
        let (data, tag) = self.remote.get(key).ok()??;
        self.kept()
            .unanswered
            .get(key)?
            .contents
            .contains(&sha256(&data))
            .then_some(tag)
    }

    /// `persistence.remove_as_read`: delete a shared object only where it is still as this node
    /// last read it.
    ///
    /// # Errors
    ///
    /// [`Failed::Conflict`] where another node changed it since.
    pub fn remove_as_read(&self, key: &str) -> Result<(), Failed> {
        let known = self.kept().read_tags.get(key).cloned();
        if let Some(tag) = known {
            self.delete(key, Some(&tag))?;
            self.kept().read_tags.remove(key);
        }
        Ok(())
    }

    /// `persistence.remove` of a shared object.
    ///
    /// # Errors
    ///
    /// The store failed.
    pub fn remove(&self, key: &str) -> Result<(), Failed> {
        self.delete(key, None)?;
        self.kept().read_tags.remove(key);
        Ok(())
    }
}

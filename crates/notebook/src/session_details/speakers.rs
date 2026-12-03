use crate::{Participant, SpeakerSource, invalid};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeSet, io};
use uuid::Uuid;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionSpeakers {
    pub participants: Vec<Participant>,
    local_count: Option<u32>,
    remote_count: Option<u32>,
}

impl SessionSpeakers {
    /// Expand old declared counts into editable unnamed slots without changing the saved metadata.
    pub fn working_copy(&self) -> io::Result<Self> {
        let mut draft = self.clone();
        for source in [SpeakerSource::Local, SpeakerSource::Remote] {
            let count = self.declared(source) as usize;
            let present = self.slots(source).count();
            // A corrupted count must not turn a notebook into billions of editable controls.
            if count.saturating_sub(present) > 1024 {
                return Err(invalid("The session's declared speaker count is invalid."));
            }
            for index in present..count {
                let base = format!(
                    "p-{}-unnamed-{}",
                    source.key().to_ascii_lowercase(),
                    index + 1
                );
                let mut id = base.clone();
                let mut suffix = 2;
                while draft.contains_id(&id) {
                    id = format!("{base}-{suffix}");
                    suffix += 1;
                }
                draft.participants.push(slot(id, source, "", None));
            }
        }
        draft.recount();
        Ok(draft)
    }

    pub fn slots(&self, source: SpeakerSource) -> impl Iterator<Item = &Participant> {
        self.participants
            .iter()
            .filter(move |person| person.side == source.key())
    }

    pub fn contains_id(&self, id: &str) -> bool {
        self.participants.iter().any(|person| person.id == id)
    }

    pub fn add(
        &mut self,
        source: SpeakerSource,
        roster_id: Option<&str>,
        name: &str,
        role: Option<&str>,
    ) -> bool {
        if roster_id.is_some_and(|id| id.is_empty() || self.contains_id(id)) {
            return false;
        }
        let id = roster_id
            .map(str::to_owned)
            .unwrap_or_else(|| format!("p-{}", Uuid::new_v4().simple()));
        self.participants.push(slot(id, source, name, role));
        self.recount();
        true
    }

    pub fn remove(&mut self, id: &str) {
        self.participants.retain(|person| person.id != id);
        self.recount();
    }

    pub fn rename(&mut self, id: &str, name: &str) {
        let Some(person) = self.participants.iter_mut().find(|person| person.id == id) else {
            return;
        };
        let name = name.trim();
        if person.name != name {
            person.name = name.to_owned();
            set_kind(person);
            self.recount();
        }
    }

    pub fn changes_attribution(&self, pending: &Self) -> bool {
        [SpeakerSource::Local, SpeakerSource::Remote]
            .into_iter()
            .any(|source| {
                self.single_label(source)
                    .is_some_and(|name| pending.single_label(source) != Some(name))
            })
            || self.participants.iter().any(|person| {
                !person.name.is_empty()
                    && person.cluster_key.is_some()
                    && !pending.participants.iter().any(|replacement| {
                        replacement.id == person.id
                            && replacement.name == person.name
                            && replacement.cluster_key == person.cluster_key
                    })
            })
    }

    pub(super) fn write_to(&self, meta: &mut Value) -> io::Result<()> {
        let mut ids = BTreeSet::new();
        if self
            .participants
            .iter()
            .any(|person| person.id.is_empty() || !ids.insert(&person.id))
        {
            return Err(invalid("Every speaker needs a unique identifier."));
        }
        meta["participants"] =
            serde_json::to_value(&self.participants).map_err(io::Error::other)?;
        meta["localCount"] = json!(self.declared(SpeakerSource::Local));
        meta["remoteCount"] = json!(self.declared(SpeakerSource::Remote));
        Ok(())
    }

    fn declared(&self, source: SpeakerSource) -> u32 {
        match source {
            SpeakerSource::Local => self.local_count,
            SpeakerSource::Remote => self.remote_count,
        }
        .unwrap_or(1)
        .max(1)
    }

    fn single_label(&self, source: SpeakerSource) -> Option<&str> {
        if self.declared(source) != 1 {
            return None;
        }
        let mut named = self.slots(source).filter(|person| !person.name.is_empty());
        let person = named.next()?;
        named.next().is_none().then_some(person.name.as_str())
    }

    fn recount(&mut self) {
        let count = |source| u32::try_from(self.slots(source).count().max(1)).unwrap_or(u32::MAX);
        let local = count(SpeakerSource::Local);
        let remote = count(SpeakerSource::Remote);
        self.local_count = Some(local);
        self.remote_count = Some(remote);
    }
}

fn slot(id: String, source: SpeakerSource, name: &str, role: Option<&str>) -> Participant {
    let mut person = Participant {
        id,
        name: name.trim().to_owned(),
        side: source.key().into(),
        role: role
            .map(str::trim)
            .filter(|role| !role.is_empty())
            .map(str::to_owned),
        is_self: false,
        cluster_key: None,
        extra: Default::default(),
    };
    set_kind(&mut person);
    person
}

fn set_kind(person: &mut Participant) {
    let kind = if person.name.is_empty() {
        person.cluster_key = None;
        "Unnamed"
    } else {
        "Named"
    };
    person.extra.insert("kind".into(), json!(kind));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editors_expand_declared_slots_and_preserve_voice_ownership_until_cleared() {
        let saved: SessionSpeakers = serde_json::from_value(json!({
            "localCount": 3, "remoteCount": 1,
            "participants": [{"id":"first","side":"Local","name":"Camille","role":"Analyst","clusterKey":"Local:2","unknown":true}],
        })).unwrap();
        let mut draft = saved.working_copy().unwrap();
        let ids: Vec<_> = draft
            .slots(SpeakerSource::Local)
            .map(|person| person.id.clone())
            .collect();
        assert_eq!(ids.len(), 3);
        assert_eq!(draft, saved.working_copy().unwrap());
        draft.rename("first", "  Cam  ");
        assert!(saved.changes_attribution(&draft));
        assert_eq!(
            draft.participants[0].cluster_key.as_deref(),
            Some("Local:2")
        );
        draft.rename("first", "");
        draft.rename(&ids[1], "Émile");
        assert!(draft.participants[0].cluster_key.is_none());
        assert_eq!(draft.participants[0].role.as_deref(), Some("Analyst"));
        let mut document = json!({});
        draft.write_to(&mut document).unwrap();
        assert_eq!(document["localCount"], 3);
        assert_eq!(document["participants"][0]["unknown"], true);
        assert_eq!(document["participants"][0]["kind"], "Unnamed");
        assert_eq!(document["participants"][1]["kind"], "Named");
    }
}

use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub enum Selection {
    Include,
    Exclude,
}

impl TryFrom<String> for Selection {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "Include" => Ok(Self::Include),
            "Exclude" => Ok(Self::Exclude),
            _ => Err("invalid selection"),
        }
    }
}

// Derived struct decoders also accept positional arrays. Require a map first,
// then let serde handle named fields and duplicate/unknown field errors.
macro_rules! object {
    ($(#[$attr:meta])* pub struct $name:ident {
        $($(#[$field_attr:meta])* pub $field:ident: $ty:ty,)+
    }) => {
        $(#[$attr])*
        #[derive(Clone, Debug, Eq, PartialEq, Serialize)]
        pub struct $name { $(pub $field: $ty,)+ }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
                struct Named;
                impl<'de> Visitor<'de> for Named {
                    type Value = $name;
                    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                        f.write_str(concat!(stringify!($name), " object"))
                    }
                    fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<$name, M::Error> {
                        #[derive(Deserialize)]
                        #[serde(deny_unknown_fields)]
                        struct Fields { $($(#[$field_attr])* $field: $ty,)+ }
                        let Fields { $($field,)+ } = Fields::deserialize(MapAccessDeserializer::new(map))?;
                        Ok($name { $($field,)+ })
                    }
                }
                input.deserialize_map(Named)
            }
        }
    };
}

object! {
    pub struct Rule {
        pub path: PathBuf,
        pub selection: Selection,
        pub required: bool,
    }
}

object! {
    /// Keys are stable resource IDs. The full previous template is the merge base.
    pub struct Template {
        pub version: String,
        #[serde(deserialize_with = "unique_rules")]
        pub rules: BTreeMap<String, Rule>,
    }
}

object! {
    /// Missing fields inherit. Explicit decisions survive equality with the default.
    #[derive(Default)]
    pub struct Override {
        pub path: Option<PathBuf>,
        pub selection: Option<Selection>,
    }
}

object! {
    pub struct Profile {
        pub device: DeviceId,
        pub revision: u64,
        pub base: Template,
        #[serde(deserialize_with = "unique_rules")]
        pub overrides: BTreeMap<String, Override>,
        #[serde(deserialize_with = "unique_rules")]
        pub local: BTreeMap<String, Rule>,
    }
}

fn valid_id(id: &str) -> bool {
    !id.trim().is_empty() && !id.chars().any(char::is_control)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct DeviceId(String);

impl TryFrom<String> for DeviceId {
    type Error = &'static str;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        valid_id(&id).then_some(Self(id)).ok_or("invalid device ID")
    }
}

impl DeviceId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

// serde_json's normal map decoder silently replaces duplicate resource IDs.
fn unique_rules<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    input: D,
) -> Result<BTreeMap<String, T>, D::Error> {
    struct Rules<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Rules<T> {
        type Value = BTreeMap<String, T>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a map of unique resource IDs")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut map: M,
        ) -> Result<Self::Value, M::Error> {
            let mut rules = BTreeMap::new();
            while let Some((id, value)) = map.next_entry::<String, T>()? {
                if !valid_id(&id) {
                    return Err(serde::de::Error::custom("invalid resource ID"));
                }
                if rules.insert(id, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate resource ID"));
                }
            }
            Ok(rules)
        }
    }
    input.deserialize_map(Rules(std::marker::PhantomData))
}

#[derive(Debug, Eq, PartialEq)]
pub enum Error {
    InvalidProfile,
    Version,
    Conflict,
    Stale,
    RevisionOverflow,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Conflict {
    Removed,
    LocalIdTaken,
    ScopeChanged,
    Required,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Choice {
    KeepOwner,
    UseTemplate,
}

type Rules = BTreeMap<String, Rule>;

fn version(template: &Template) -> Result<u64, Error> {
    template
        .version
        .parse::<u64>()
        .ok()
        .filter(|v| v.to_string() == template.version)
        .ok_or(Error::Version)
}

fn validate(rules: &Rules) -> Result<(), Error> {
    let mut paths = std::collections::BTreeSet::new();
    for (id, rule) in rules {
        let path = rule.path.to_str().ok_or(Error::InvalidProfile)?;
        if !valid_id(id)
            || !rule.path.is_absolute()
            || path.contains('\0')
            || (path != "/" && path[1..].split('/').any(|p| matches!(p, "" | "." | "..")))
            || !paths.insert(path)
            || (rule.required && rule.selection == Selection::Exclude)
        {
            return Err(Error::InvalidProfile);
        }
    }
    Ok(())
}

impl Profile {
    /// Parse a private snapshot without logging its paths or identifiers.
    pub fn from_json(bytes: &[u8]) -> Result<Self, Error> {
        let profile: Self = serde_json::from_slice(bytes).map_err(|_| Error::InvalidProfile)?;
        profile.effective()?;
        Ok(profile)
    }

    pub fn to_json(&self) -> Result<Vec<u8>, Error> {
        self.effective()?;
        serde_json::to_vec(self).map_err(|_| Error::InvalidProfile)
    }

    /// Validate the pinned template and resolve explicit fields without filesystem access.
    pub fn effective(&self) -> Result<Rules, Error> {
        version(&self.base)?;
        validate(&self.base.rules)?;
        let mut rules = self.base.rules.clone();
        for (id, patch) in &self.overrides {
            if patch.path.is_none() && patch.selection.is_none() {
                return Err(Error::InvalidProfile);
            }
            let rule = rules.get_mut(id).ok_or(Error::InvalidProfile)?;
            if let Some(path) = &patch.path {
                rule.path = path.clone()
            }
            if let Some(selection) = patch.selection {
                rule.selection = selection
            }
        }
        for (id, rule) in &self.local {
            if rules.insert(id.clone(), rule.clone()).is_some() {
                return Err(Error::InvalidProfile);
            }
        }
        validate(&rules)?;
        Ok(rules)
    }

    pub fn review(&self, next: Template) -> Result<Review, Error> {
        let old = self.effective()?;
        validate(&next.rules)?;
        if version(&next)? < version(&self.base)?
            || (next.version == self.base.version && next != self.base)
        {
            return Err(Error::Version);
        }
        let mut pending = BTreeMap::new();
        for (id, patch) in &self.overrides {
            let base = &self.base.rules[id];
            let Some(new) = next.rules.get(id) else {
                pending.insert(id.clone(), Conflict::Removed);
                continue;
            };
            let owner = &old[id];
            if new.required && patch.selection == Some(Selection::Exclude) {
                pending.insert(id.clone(), Conflict::Required);
            } else if (base.path != new.path && owner.path != new.path)
                || (base.selection != new.selection
                    && owner.path != new.path
                    && patch.selection.is_none())
            {
                pending.insert(id.clone(), Conflict::ScopeChanged);
            }
        }
        for id in self.local.keys() {
            if next.rules.contains_key(id) {
                pending.insert(id.clone(), Conflict::LocalIdTaken);
            }
        }
        let mut candidate = self.clone();
        if next != self.base {
            candidate.revision = self
                .revision
                .checked_add(1)
                .ok_or(Error::RevisionOverflow)?;
            candidate.base = next;
        }
        Ok(Review {
            original: self.clone(),
            candidate,
            old,
            pending,
        })
    }
}

/// A review is tied to the full device snapshot. No writes or automatic refresh.
pub struct Review {
    original: Profile,
    candidate: Profile,
    old: Rules,
    pending: BTreeMap<String, Conflict>,
}

impl Review {
    pub fn conflicts(&self) -> &BTreeMap<String, Conflict> {
        &self.pending
    }

    pub fn resolve(&mut self, id: &str, choice: Choice) -> Result<(), Error> {
        let conflict = *self.pending.get(id).ok_or(Error::Conflict)?;
        match choice {
            Choice::UseTemplate => {
                self.candidate.overrides.remove(id);
                self.candidate.local.remove(id);
            }
            Choice::KeepOwner => {
                let old = &self.old[id];
                if let Some(new) = self.candidate.base.rules.get(id) {
                    if new.required && old.selection == Selection::Exclude
                        || conflict == Conflict::LocalIdTaken
                    {
                        return Err(Error::Conflict);
                    }
                    let patch = self
                        .candidate
                        .overrides
                        .get_mut(id)
                        .ok_or(Error::Conflict)?;
                    // Preserve inherited fields that still have the same meaning.
                    if old.path != new.path {
                        patch.path = Some(old.path.clone());
                    }
                    if old.selection != new.selection {
                        patch.selection = Some(old.selection);
                    }
                } else {
                    self.candidate.overrides.remove(id);
                    self.candidate.local.insert(id.into(), old.clone());
                }
            }
        }
        self.pending.remove(id);
        Ok(())
    }

    /// Includes incoming defaults even when an explicit owner pin masks them.
    pub fn incoming(&self) -> &Template {
        &self.candidate.base
    }

    fn checked_rules(&self) -> Result<Rules, Error> {
        if !self.pending.is_empty() {
            return Err(Error::Conflict);
        }
        self.candidate.effective()
    }

    pub fn changes(&self) -> Result<Vec<Change>, Error> {
        let next = self.checked_rules()?;
        let ids = self
            .old
            .keys()
            .chain(next.keys())
            .collect::<std::collections::BTreeSet<_>>();
        Ok(ids
            .into_iter()
            .filter(|id| self.old.get(*id) != next.get(*id))
            .map(|id| Change {
                id: id.clone(),
                before: self.old.get(id).cloned(),
                after: next.get(id).cloned(),
            })
            .collect())
    }

    /// In-memory compare and replace. A future durable caller must hold its own lock.
    pub fn apply(self, current: &mut Profile) -> Result<(), Error> {
        // Path equality can ignore noncanonical syntax such as an embedded ".".
        current.effective()?;
        if *current != self.original {
            return Err(Error::Stale);
        }
        self.checked_rules()?;
        *current = self.candidate;
        Ok(())
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct Change {
    pub id: String,
    pub before: Option<Rule>,
    pub after: Option<Rule>,
}

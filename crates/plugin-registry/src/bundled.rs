//! Bundled plugin rows for registry refresh (spawn shape lands in B0c-3).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BundledSpawn {
    PluginRun,
    Sibling(&'static str),
}

#[derive(Clone, Copy, Debug)]
pub struct BundledRow {
    pub id: &'static str,
    pub manifest: &'static str,
    pub spawn: BundledSpawn,
}

impl BundledRow {
    pub fn from_ordered(
        id: &'static str,
        manifest: &'static str,
        executable: Option<&'static str>,
    ) -> Self {
        let spawn = match executable {
            Some(name) => BundledSpawn::Sibling(name),
            None => BundledSpawn::PluginRun,
        };
        Self {
            id,
            manifest,
            spawn,
        }
    }
}

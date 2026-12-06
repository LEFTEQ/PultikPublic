//! A browser's shaped runs by id. The browser backend rasterizes a whole run, not a glyph, so a
//! glyph key names its run by an id from here. The registry starts over with the shape cache
//! (`TextSystem::shape`), and its ids never do: a key shaped before names no run after, never
//! another string (which would draw the wrong text, or leave an empty raster in the atlas under
//! the id a new run then takes).

use std::collections::HashMap;

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Debug, Default)]
pub(crate) struct Runs {
    /// The id of `texts[0]`; every id before it was forgotten. Ids wrap at `u32::MAX`, so one
    /// names another string only after 2³² runs.
    base: u32,
    texts: Vec<String>,
    ids: HashMap<String, u32>,
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
impl Runs {
    /// `text`'s id, registering it on first sight.
    pub(crate) fn id(&mut self, text: &str) -> u32 {
        if let Some(&id) = self.ids.get(text) {
            return id;
        }
        let id = self.base.wrapping_add(self.texts.len() as u32);
        self.texts.push(text.into());
        self.ids.insert(text.into(), id);
        id
    }

    /// The run `id` names, `None` for one forgotten.
    pub(crate) fn get(&self, id: u32) -> Option<&str> {
        self.texts
            .get(id.wrapping_sub(self.base) as usize)
            .map(String::as_str)
    }

    /// Forget every run; the next id follows the last one given.
    pub(crate) fn forget(&mut self) {
        self.base = self.base.wrapping_add(self.texts.len() as u32);
        self.texts.clear();
        self.ids.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.texts.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_from_before_the_registry_started_over_names_no_run_after() {
        let mut runs = Runs::default();
        let old: Vec<u32> = (0..100).map(|i| runs.id(&format!("old {i}"))).collect();
        assert_eq!(runs.get(old[7]), Some("old 7"));
        runs.forget();
        assert_eq!(runs.len(), 0, "nothing kept");
        let new: Vec<u32> = (0..200).map(|i| runs.id(&format!("new {i}"))).collect();
        for id in &old {
            assert_eq!(runs.get(*id), None, "id {id} was forgotten");
            assert!(!new.contains(id), "id {id} names a new run");
        }
        assert_eq!(runs.get(new[7]), Some("new 7"));
        // The same text shaped again takes a fresh id.
        runs.forget();
        let again = runs.id("new 7");
        assert_ne!(again, new[7]);
        assert_eq!(runs.get(again), Some("new 7"));
    }

    #[test]
    fn ids_wrap_without_a_panic() {
        let mut runs = Runs {
            base: u32::MAX - 1,
            ..Runs::default()
        };
        let ids = [runs.id("a"), runs.id("b"), runs.id("c")];
        assert_eq!(ids, [u32::MAX - 1, u32::MAX, 0]);
        assert_eq!(runs.get(0), Some("c"));
        runs.forget();
        assert_eq!((runs.id("d"), runs.get(u32::MAX)), (1, None));
    }
}

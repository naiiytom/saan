use std::any::{Any, TypeId};
use std::collections::{BTreeMap, HashMap};
use std::fmt::{Debug, Write};
use std::sync::Arc;

/// Marker trait for any component ("Strand") that can be woven onto an entity in [`World`].
///
/// `Clone` lets the World snapshot itself for the Spool; `Debug` feeds [`World::state_hash`].
pub trait Strand: Any + Send + Sync + Clone + Debug + 'static {
    /// Human-readable strand type name used by the Loom scheduler and inspector.
    fn strand_name() -> &'static str
    where
        Self: Sized,
    {
        std::any::type_name::<Self>()
    }
}

impl<T: Any + Send + Sync + Clone + Debug + 'static> Strand for T {}

/// The Strands one Weft reads and writes, declared by type so a typo cannot compile.
#[derive(Debug, Clone, Default)]
pub struct Access {
    pub(crate) reads: BTreeMap<&'static str, TypeId>,
    pub(crate) writes: BTreeMap<&'static str, TypeId>,
    pub(crate) exclusive: bool,
}

impl Access {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reads<T: Strand>(mut self) -> Self {
        self.reads.insert(short_name::<T>(), TypeId::of::<T>());
        self
    }

    pub fn writes<T: Strand>(mut self) -> Self {
        self.writes.insert(short_name::<T>(), TypeId::of::<T>());
        self
    }

    /// The Weft spawns or despawns Warps (or touches arbitrary Strands), so it runs alone.
    pub fn exclusive(mut self) -> Self {
        self.exclusive = true;
        self
    }

    /// Whether two Wefts would clash if they ran at the same time.
    pub(crate) fn conflicts_with(&self, other: &Access) -> bool {
        let hits = |a: &Access, b: &Access| {
            a.writes.values().any(|id| b.writes.values().chain(b.reads.values()).any(|o| o == id))
        };
        self.exclusive || other.exclusive || hits(self, other) || hits(other, self)
    }

    fn can_read(&self, id: TypeId) -> bool {
        self.exclusive || self.can_write(id) || self.reads.values().any(|t| *t == id)
    }

    fn can_write(&self, id: TypeId) -> bool {
        self.exclusive || self.writes.values().any(|t| *t == id)
    }
}

fn short_name<T: 'static>() -> &'static str {
    let name = std::any::type_name::<T>();
    name.rsplit("::").next().unwrap_or(name)
}

/// Identifier for a live entity ("Warp thread") in the [`World`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
pub struct EntityId {
    pub index: u32,
    pub generation: u32,
}

impl std::fmt::Display for EntityId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "e{}v{}", self.index, self.generation)
    }
}

trait AnyColumn: Send + Sync {
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
    fn remove(&mut self, entity: EntityId);
    fn contains(&self, entity: EntityId) -> bool;
    fn len(&self) -> usize;
    fn clone_column(&self) -> Arc<dyn AnyColumn>;
    fn write_debug(&self, out: &mut dyn Write);
}

#[derive(Clone)]
struct StrandColumn<T: Strand> {
    data: BTreeMap<EntityId, T>,
}

impl<T: Strand> Default for StrandColumn<T> {
    fn default() -> Self {
        Self {
            data: BTreeMap::new(),
        }
    }
}

impl<T: Strand> AnyColumn for StrandColumn<T> {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn remove(&mut self, entity: EntityId) {
        self.data.remove(&entity);
    }

    fn contains(&self, entity: EntityId) -> bool {
        self.data.contains_key(&entity)
    }

    fn len(&self) -> usize {
        self.data.len()
    }

    fn clone_column(&self) -> Arc<dyn AnyColumn> {
        Arc::new(self.clone())
    }

    fn write_debug(&self, out: &mut dyn Write) {
        let _ = write!(out, "{:?}", self.data);
    }
}

/// Mutable access to a column, copying it first if a Spool snapshot still shares it.
fn column_mut(column: &mut Arc<dyn AnyColumn>) -> &mut dyn AnyColumn {
    if Arc::get_mut(column).is_none() {
        *column = column.clone_column();
    }
    Arc::get_mut(column).expect("column is uniquely owned after copying")
}

/// FNV-1a: small, and stable across runs and Rust versions.
struct Fnv(u64);

impl Write for Fnv {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        for b in s.bytes() {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        Ok(())
    }
}

/// The ECS container holding all entities (Warp threads) and their attached [`Strand`] components.
///
/// Cloning is cheap: columns are shared until one side writes to them.
#[derive(Clone, Default)]
pub struct World {
    generations: Vec<u32>,
    free_indices: Vec<u32>,
    alive: Vec<bool>,
    columns: HashMap<TypeId, Arc<dyn AnyColumn>>,
    strand_names: BTreeMap<&'static str, TypeId>,
    /// Set while a Weft holds this World, so undeclared access fails loudly.
    guard: Option<(&'static str, Arc<Access>)>,
}

impl World {
    pub fn new() -> Self {
        Self::default()
    }

    /// Spawns a new empty entity (Warp thread).
    pub fn spawn(&mut self) -> EntityId {
        self.check_structural();
        if let Some(index) = self.free_indices.pop() {
            let idx = index as usize;
            self.alive[idx] = true;
            EntityId {
                index,
                generation: self.generations[idx],
            }
        } else {
            let index = self.generations.len() as u32;
            self.generations.push(0);
            self.alive.push(true);
            EntityId {
                index,
                generation: 0,
            }
        }
    }

    /// Despawns an entity and removes all of its attached strands.
    pub fn despawn(&mut self, entity: EntityId) -> bool {
        self.check_structural();
        if !self.is_alive(entity) {
            return false;
        }
        let idx = entity.index as usize;
        self.alive[idx] = false;
        self.generations[idx] = self.generations[idx].wrapping_add(1);
        self.free_indices.push(entity.index);

        for col in self.columns.values_mut() {
            if col.contains(entity) {
                column_mut(col).remove(entity);
            }
        }
        true
    }

    /// Returns `true` if `entity` is currently alive in the world.
    pub fn is_alive(&self, entity: EntityId) -> bool {
        let idx = entity.index as usize;
        idx < self.alive.len() && self.alive[idx] && self.generations[idx] == entity.generation
    }

    /// Returns the total number of live entities.
    pub fn entity_count(&self) -> usize {
        self.alive.iter().filter(|&&alive| alive).count()
    }

    /// Returns an iterator over all live entities in deterministic order.
    pub fn entities(&self) -> impl Iterator<Item = EntityId> + '_ {
        self.alive
            .iter()
            .enumerate()
            .filter_map(|(idx, &alive)| {
                if alive {
                    Some(EntityId {
                        index: idx as u32,
                        generation: self.generations[idx],
                    })
                } else {
                    None
                }
            })
    }

    /// Attaches or overwrites a [`Strand`] component on `entity`.
    pub fn weave_strand<T: Strand>(&mut self, entity: EntityId, strand: T) -> &mut Self {
        assert!(self.is_alive(entity), "Cannot weave strand onto dead entity {entity}");
        let type_id = TypeId::of::<T>();
        self.check_write::<T>();
        self.strand_names.insert(T::strand_name(), type_id);
        let col = self
            .columns
            .entry(type_id)
            .or_insert_with(|| Arc::new(StrandColumn::<T>::default()));
        let typed = column_mut(col)
            .as_any_mut()
            .downcast_mut::<StrandColumn<T>>()
            .expect("TypeId mismatch in StrandColumn");
        typed.data.insert(entity, strand);
        self
    }

    /// Returns `true` if `entity` has a strand of type `T`.
    pub fn has_strand<T: Strand>(&self, entity: EntityId) -> bool {
        self.check_read::<T>();
        self.columns
            .get(&TypeId::of::<T>())
            .map(|col| col.contains(entity))
            .unwrap_or(false)
    }

    /// Retrieves an immutable reference to a [`Strand`] on `entity`.
    pub fn get_strand<T: Strand>(&self, entity: EntityId) -> Option<&T> {
        self.check_read::<T>();
        let col = self.columns.get(&TypeId::of::<T>())?;
        let typed = col.as_any().downcast_ref::<StrandColumn<T>>()?;
        typed.data.get(&entity)
    }

    /// Retrieves a mutable reference to a [`Strand`] on `entity`.
    pub fn get_strand_mut<T: Strand>(&mut self, entity: EntityId) -> Option<&mut T> {
        self.check_write::<T>();
        let col = self.columns.get_mut(&TypeId::of::<T>())?;
        if !col.contains(entity) {
            return None;
        }
        let typed = column_mut(col).as_any_mut().downcast_mut::<StrandColumn<T>>()?;
        typed.data.get_mut(&entity)
    }

    /// Removes a [`Strand`] from `entity` and returns it if present.
    pub fn unweave_strand<T: Strand>(&mut self, entity: EntityId) -> Option<T> {
        self.check_write::<T>();
        let col = self.columns.get_mut(&TypeId::of::<T>())?;
        let typed = column_mut(col).as_any_mut().downcast_mut::<StrandColumn<T>>()?;
        typed.data.remove(&entity)
    }

    /// Iterates over all `(EntityId, &T)` pairs for a given strand type `T`.
    pub fn query<T: Strand>(&self) -> impl Iterator<Item = (EntityId, &T)> {
        self.check_read::<T>();
        self.columns
            .get(&TypeId::of::<T>())
            .and_then(|col| col.as_any().downcast_ref::<StrandColumn<T>>())
            .into_iter()
            .flat_map(|typed| typed.data.iter().map(|(&e, v)| (e, v)))
    }

    /// Iterates mutably over all `(EntityId, &mut T)` pairs for a given strand type `T`.
    pub fn query_mut<T: Strand>(&mut self) -> impl Iterator<Item = (EntityId, &mut T)> {
        self.check_write::<T>();
        self.columns
            .get_mut(&TypeId::of::<T>())
            // An empty column yields nothing, so don't copy a shared one just to find that out.
            .filter(|col| col.len() > 0)
            .and_then(|col| column_mut(col).as_any_mut().downcast_mut::<StrandColumn<T>>())
            .into_iter()
            .flat_map(|typed| typed.data.iter_mut().map(|(&e, v)| (e, v)))
    }

    /// Queries entities that have both strand `A` and strand `B`.
    pub fn query_pair<A: Strand, B: Strand>(&self) -> Vec<(EntityId, &A, &B)> {
        self.query::<A>()
            .filter_map(|(entity, a)| self.get_strand::<B>(entity).map(|b| (entity, a, b)))
            .collect()
    }

    /// Hash of every Warp and Strand, for checking that two runs ended in exactly the same state.
    pub fn state_hash(&self) -> u64 {
        let mut hash = Fnv(0xcbf2_9ce4_8422_2325);
        let _ = write!(hash, "{:?}{:?}{:?}", self.generations, self.free_indices, self.alive);
        for (name, id) in &self.strand_names {
            if let Some(col) = self.columns.get(id).filter(|c| c.len() > 0) {
                let _ = hash.write_str(name);
                col.write_debug(&mut hash);
            }
        }
        hash.0
    }

    /// Splits off a World that one Weft can own while others run beside it.
    /// Written columns move out (so writing them never copies); read columns are shared.
    pub(crate) fn fork(&mut self, weft: &'static str, access: &Arc<Access>) -> World {
        let mut columns = HashMap::new();
        for id in access.writes.values() {
            if let Some(col) = self.columns.remove(id) {
                columns.insert(*id, col);
            }
        }
        for id in access.reads.values() {
            if let Some(col) = self.columns.get(id) {
                columns.insert(*id, Arc::clone(col));
            }
        }
        World {
            generations: self.generations.clone(),
            free_indices: Vec::new(),
            alive: self.alive.clone(),
            columns,
            strand_names: BTreeMap::new(),
            guard: Some((weft, Arc::clone(access))),
        }
    }

    /// Takes back the columns a forked World was allowed to write.
    pub(crate) fn join(&mut self, mut fork: World) {
        let Some((_, access)) = fork.guard.take() else {
            return;
        };
        for id in access.writes.values() {
            if let Some(col) = fork.columns.remove(id) {
                self.columns.insert(*id, col);
            }
        }
        self.strand_names.append(&mut fork.strand_names);
    }

    pub(crate) fn set_guard(&mut self, guard: Option<(&'static str, Arc<Access>)>) {
        self.guard = guard;
    }

    fn check_read<T: Strand>(&self) {
        if let Some((weft, access)) = &self.guard {
            assert!(
                access.can_read(TypeId::of::<T>()),
                "Weft '{weft}' read {} without declaring it",
                short_name::<T>()
            );
        }
    }

    fn check_write<T: Strand>(&self) {
        if let Some((weft, access)) = &self.guard {
            assert!(
                access.can_write(TypeId::of::<T>()),
                "Weft '{weft}' wrote {} without declaring it",
                short_name::<T>()
            );
        }
    }

    fn check_structural(&self) {
        if let Some((weft, access)) = &self.guard {
            assert!(access.exclusive, "Weft '{weft}' spawned or despawned a Warp without declaring exclusive()");
        }
    }

    /// Returns a summary map of registered strand type names to their active instance counts.
    pub fn strand_counts(&self) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for (&name, &type_id) in &self.strand_names {
            if let Some(col) = self.columns.get(&type_id) {
                let short = name.rsplit("::").next().unwrap_or(name).to_string();
                counts.insert(short, col.len());
            }
        }
        counts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    struct Health(i32);

    #[derive(Debug, Clone, PartialEq)]
    struct Mana(i32);

    #[test]
    fn spawn_weave_and_query_strands() {
        let mut world = World::new();
        let e1 = world.spawn();
        let e2 = world.spawn();

        world.weave_strand(e1, Health(100)).weave_strand(e1, Mana(50));
        world.weave_strand(e2, Health(80));

        assert_eq!(world.entity_count(), 2);
        assert_eq!(world.get_strand::<Health>(e1), Some(&Health(100)));
        assert_eq!(world.get_strand::<Mana>(e2), None);

        let pairs = world.query_pair::<Health, Mana>();
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0, e1);
    }

    #[test]
    fn despawn_increments_generation_and_cleans_strands() {
        let mut world = World::new();
        let e1 = world.spawn();
        world.weave_strand(e1, Health(100));

        assert!(world.despawn(e1));
        assert!(!world.is_alive(e1));
        assert_eq!(world.get_strand::<Health>(e1), None);

        let e2 = world.spawn();
        assert_eq!(e2.index, e1.index);
        assert_eq!(e2.generation, e1.generation + 1);
    }

    #[test]
    fn a_cloned_world_is_an_independent_snapshot_with_the_same_hash() {
        let mut world = World::new();
        let e = world.spawn();
        world.weave_strand(e, Health(100));

        let snapshot = world.clone();
        assert_eq!(snapshot.state_hash(), world.state_hash());

        world.get_strand_mut::<Health>(e).unwrap().0 = 1;
        assert_eq!(snapshot.get_strand::<Health>(e), Some(&Health(100)));
        assert_ne!(snapshot.state_hash(), world.state_hash());
    }
}

//! Fixed-capacity containers.
//!
//! All are `Copy` and `repr(C)`, and their unused slots always hold `T::default()`, so a
//! message can be copied whole between threads and its bytes are the same for the same
//! contents. Overflow is defined: the write is dropped and the caller is told.

use core::fmt;
use core::ops::{Deref, DerefMut};

use crate::ids::{MAX_ROBOTS, RobotId};

/// A vector with inline storage for `N` items.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct FixedVec<T, const N: usize> {
    len: u32,
    items: [T; N],
}

impl<T: Copy + Default, const N: usize> FixedVec<T, N> {
    pub const CAPACITY: usize = N;

    pub fn new() -> Self {
        Self { len: 0, items: [T::default(); N] }
    }

    pub const fn len(&self) -> usize {
        self.len as usize
    }
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub const fn is_full(&self) -> bool {
        self.len as usize == N
    }

    /// Appends `value`. Returns `false`, leaving the vector unchanged, when it is full.
    #[must_use = "false means the value was dropped"]
    pub fn push(&mut self, value: T) -> bool {
        if self.is_full() {
            return false;
        }
        self.items[self.len as usize] = value;
        self.len += 1;
        true
    }

    pub fn pop(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        Some(core::mem::take(&mut self.items[self.len as usize]))
    }

    pub fn clear(&mut self) {
        self.truncate(0);
    }

    pub fn truncate(&mut self, len: usize) {
        while self.len as usize > len {
            self.len -= 1;
            self.items[self.len as usize] = T::default();
        }
    }

    /// Inserts at `index`, shifting later items up. Returns `false` when full.
    /// Panics when `index > len`.
    #[must_use = "false means the value was dropped"]
    pub fn insert(&mut self, index: usize, value: T) -> bool {
        assert!(index <= self.len());
        if self.is_full() {
            return false;
        }
        let len = self.len();
        self.items.copy_within(index..len, index + 1);
        self.items[index] = value;
        self.len += 1;
        true
    }

    /// Removes the item at `index`, keeping the order of the rest. Panics when out of range.
    pub fn remove(&mut self, index: usize) -> T {
        let len = self.len();
        assert!(index < len);
        let value = self.items[index];
        self.items.copy_within(index + 1..len, index);
        self.len -= 1;
        self.items[len - 1] = T::default();
        value
    }

    /// Removes the item at `index` by moving the last one into its place.
    /// Panics when out of range.
    pub fn swap_remove(&mut self, index: usize) -> T {
        let len = self.len();
        assert!(index < len);
        let value = self.items[index];
        self.items[index] = self.items[len - 1];
        self.len -= 1;
        self.items[len - 1] = T::default();
        value
    }

    /// Keeps the items for which `keep` returns true, in order.
    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        let len = self.len();
        let mut kept = 0;
        for i in 0..len {
            if keep(&self.items[i]) {
                self.items[kept] = self.items[i];
                kept += 1;
            }
        }
        self.truncate_from(kept, len);
    }

    /// Appends as many of `values` as fit and returns how many that was.
    #[must_use = "values that do not fit are dropped"]
    pub fn extend_from_slice(&mut self, values: &[T]) -> usize {
        let count = values.len().min(N - self.len());
        let len = self.len();
        self.items[len..len + count].copy_from_slice(&values[..count]);
        self.len += count as u32;
        count
    }

    pub fn as_slice(&self) -> &[T] {
        &self.items[..self.len as usize]
    }
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        &mut self.items[..self.len as usize]
    }

    #[cfg(test)]
    fn raw(&self) -> &[T; N] {
        &self.items
    }

    fn truncate_from(&mut self, new_len: usize, old_len: usize) {
        for item in &mut self.items[new_len..old_len] {
            *item = T::default();
        }
        self.len = new_len as u32;
    }
}

impl<T: Copy + Default, const N: usize> Default for FixedVec<T, N> {
    fn default() -> Self {
        Self::new()
    }
}
impl<T: Copy + Default, const N: usize> Deref for FixedVec<T, N> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}
impl<T: Copy + Default, const N: usize> DerefMut for FixedVec<T, N> {
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}
impl<T: Copy + Default + PartialEq, const N: usize> PartialEq for FixedVec<T, N> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}
impl<T: Copy + Default + fmt::Debug, const N: usize> fmt::Debug for FixedVec<T, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.as_slice()).finish()
    }
}
impl<'a, T: Copy + Default, const N: usize> IntoIterator for &'a FixedVec<T, N> {
    type Item = &'a T;
    type IntoIter = core::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}
impl<'a, T: Copy + Default, const N: usize> IntoIterator for &'a mut FixedVec<T, N> {
    type Item = &'a mut T;
    type IntoIter = core::slice::IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.as_mut_slice().iter_mut()
    }
}
/// Collects the first `N` items and drops the rest.
impl<T: Copy + Default, const N: usize> FromIterator<T> for FixedVec<T, N> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut out = Self::new();
        for value in iter.into_iter().take(N) {
            let _ = out.push(value);
        }
        out
    }
}

/// UTF-8 text with inline storage for `N` bytes. Longer text is cut at a character boundary.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(C)]
pub struct FixedStr<const N: usize> {
    len: u16,
    bytes: [u8; N],
}

impl<const N: usize> FixedStr<N> {
    pub const CAPACITY: usize = N;

    pub const fn new() -> Self {
        const { assert!(N <= u16::MAX as usize, "the length is a u16") };
        Self { len: 0, bytes: [0; N] }
    }

    /// Copies `text`, cut to fit.
    pub fn from_str_truncated(text: &str) -> Self {
        let mut out = Self::new();
        let _ = out.push_str(text);
        out
    }

    /// Appends as much of `text` as fits. Returns `false` when it was cut.
    #[must_use = "false means the text was cut"]
    pub fn push_str(&mut self, text: &str) -> bool {
        let room = N - self.len as usize;
        let mut take = text.len().min(room);
        while !text.is_char_boundary(take) {
            take -= 1;
        }
        let len = self.len as usize;
        self.bytes[len..len + take].copy_from_slice(&text.as_bytes()[..take]);
        self.len += take as u16;
        take == text.len()
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }

    pub fn as_str(&self) -> &str {
        // Only whole characters are ever stored, so this cannot fail. The check is the price
        // of keeping this crate free of `unsafe`.
        core::str::from_utf8(&self.bytes[..self.len as usize]).unwrap_or("")
    }

    pub const fn len(&self) -> usize {
        self.len as usize
    }
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[cfg(test)]
    fn raw(&self) -> &[u8; N] {
        &self.bytes
    }
}

impl<const N: usize> Default for FixedStr<N> {
    fn default() -> Self {
        Self::new()
    }
}
impl<const N: usize> From<&str> for FixedStr<N> {
    fn from(text: &str) -> Self {
        Self::from_str_truncated(text)
    }
}
impl<const N: usize> Deref for FixedStr<N> {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}
impl<const N: usize> fmt::Display for FixedStr<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
impl<const N: usize> fmt::Debug for FixedStr<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}
/// `write!` into a `FixedStr` never fails; text that does not fit is cut.
impl<const N: usize> fmt::Write for FixedStr<N> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let _ = self.push_str(text);
        Ok(())
    }
}

/// One slot per robot id, each present or absent.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct RobotArray<T> {
    present: u16,
    items: [T; MAX_ROBOTS],
}

impl<T: Copy + Default> RobotArray<T> {
    pub fn new() -> Self {
        Self { present: 0, items: [T::default(); MAX_ROBOTS] }
    }

    pub const fn len(&self) -> usize {
        self.present.count_ones() as usize
    }
    pub const fn is_empty(&self) -> bool {
        self.present == 0
    }
    pub const fn contains(&self, id: RobotId) -> bool {
        self.present & (1 << id.index()) != 0
    }

    /// Bit `i` is set when robot `i` is present.
    pub const fn mask(&self) -> u16 {
        self.present
    }

    pub fn get(&self, id: RobotId) -> Option<&T> {
        self.contains(id).then(|| &self.items[id.index()])
    }
    pub fn get_mut(&mut self, id: RobotId) -> Option<&mut T> {
        self.contains(id).then(|| &mut self.items[id.index()])
    }

    /// Sets the slot and returns what it held.
    pub fn insert(&mut self, id: RobotId, value: T) -> Option<T> {
        let old = self.get(id).copied();
        self.items[id.index()] = value;
        self.present |= 1 << id.index();
        old
    }

    pub fn remove(&mut self, id: RobotId) -> Option<T> {
        let old = self.get(id).copied();
        self.items[id.index()] = T::default();
        self.present &= !(1 << id.index());
        old
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }

    /// The present ids in ascending order.
    pub fn ids(&self) -> impl Iterator<Item = RobotId> + use<T> {
        let present = self.present;
        RobotId::all().filter(move |id| present & (1 << id.index()) != 0)
    }

    /// The present robots in ascending id order.
    pub fn iter(&self) -> impl Iterator<Item = (RobotId, &T)> {
        RobotId::all().zip(&self.items).filter(|(id, _)| self.present & (1 << id.index()) != 0)
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (RobotId, &mut T)> {
        let present = self.present;
        RobotId::all().zip(&mut self.items).filter(move |(id, _)| present & (1 << id.index()) != 0)
    }

    #[cfg(test)]
    fn raw(&self) -> &[T; MAX_ROBOTS] {
        &self.items
    }
}

impl<T: Copy + Default> Default for RobotArray<T> {
    fn default() -> Self {
        Self::new()
    }
}
impl<T: Copy + Default + PartialEq> PartialEq for RobotArray<T> {
    fn eq(&self, other: &Self) -> bool {
        self.present == other.present && self.iter().eq(other.iter())
    }
}
impl<T: Copy + Default + fmt::Debug> fmt::Debug for RobotArray<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

/// The last `N` items pushed, oldest first.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Ring<T, const N: usize> {
    /// Index of the oldest item.
    head: u32,
    len: u32,
    items: [T; N],
}

impl<T: Copy + Default, const N: usize> Ring<T, N> {
    pub const CAPACITY: usize = N;

    pub fn new() -> Self {
        const { assert!(N > 0, "a ring needs a slot") };
        Self { head: 0, len: 0, items: [T::default(); N] }
    }

    pub const fn len(&self) -> usize {
        self.len as usize
    }
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub const fn is_full(&self) -> bool {
        self.len as usize == N
    }

    /// Appends `value`. When full, the oldest item is overwritten and returned.
    pub fn push(&mut self, value: T) -> Option<T> {
        if self.is_full() {
            let head = self.head as usize;
            let old = core::mem::replace(&mut self.items[head], value);
            self.head = ((head + 1) % N) as u32;
            Some(old)
        } else {
            let slot = (self.head as usize + self.len as usize) % N;
            self.items[slot] = value;
            self.len += 1;
            None
        }
    }

    pub fn pop_oldest(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        let head = self.head as usize;
        self.head = ((head + 1) % N) as u32;
        self.len -= 1;
        Some(core::mem::take(&mut self.items[head]))
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }

    /// Item `index` counted from the oldest.
    pub fn get(&self, index: usize) -> Option<&T> {
        (index < self.len()).then(|| &self.items[(self.head as usize + index) % N])
    }

    pub fn oldest(&self) -> Option<&T> {
        self.get(0)
    }
    pub fn newest(&self) -> Option<&T> {
        self.len().checked_sub(1).and_then(|last| self.get(last))
    }

    /// Oldest to newest.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> + ExactSizeIterator + Clone {
        let head = self.head as usize;
        (0..self.len()).map(move |i| &self.items[(head + i) % N])
    }

    /// Oldest to newest.
    pub fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut T> {
        let (head, len) = (self.head as usize, self.len());
        let (wrapped, straight) = self.items.split_at_mut(head);
        let first = len.min(straight.len());
        straight[..first].iter_mut().chain(wrapped[..len - first].iter_mut())
    }
}

impl<T: Copy + Default, const N: usize> Default for Ring<T, N> {
    fn default() -> Self {
        Self::new()
    }
}
impl<T: Copy + Default + PartialEq, const N: usize> PartialEq for Ring<T, N> {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}
impl<T: Copy + Default + fmt::Debug, const N: usize> fmt::Debug for Ring<T, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

#[cfg(test)]
mod tests {
    use core::fmt::Write;

    use super::*;

    #[test]
    fn fixed_vec_basics() {
        let mut v: FixedVec<u32, 4> = FixedVec::new();
        assert!(v.is_empty());
        assert!(v.push(1) && v.push(2) && v.push(3) && v.push(4));
        assert!(!v.push(5), "a full vector drops the write");
        assert_eq!(v.as_slice(), &[1, 2, 3, 4]);
        assert_eq!(v.remove(1), 2);
        assert_eq!(v.as_slice(), &[1, 3, 4]);
        assert!(v.insert(0, 9));
        assert_eq!(v.as_slice(), &[9, 1, 3, 4]);
        assert_eq!(v.swap_remove(0), 9);
        assert_eq!(v.as_slice(), &[4, 1, 3]);
        v.retain(|x| *x != 1);
        assert_eq!(v.as_slice(), &[4, 3]);
        assert_eq!(v.pop(), Some(3));
        assert_eq!(v.extend_from_slice(&[7, 7, 7, 7]), 3);
        assert_eq!(v.iter().sum::<u32>(), 25);
        let collected: FixedVec<u32, 2> = (0..10).collect();
        assert_eq!(collected.as_slice(), &[0, 1]);
    }

    #[test]
    fn fixed_vec_unused_slots_are_default() {
        let mut v: FixedVec<u32, 4> = [5, 6, 7, 8].into_iter().collect();
        v.remove(0);
        v.swap_remove(0);
        v.retain(|x| *x == 7);
        v.pop();
        assert_eq!(v.raw(), &[0; 4]);
        let mut a: FixedVec<u32, 4> = [1, 2, 3].into_iter().collect();
        a.truncate(1);
        let b: FixedVec<u32, 4> = [1].into_iter().collect();
        assert_eq!(a.raw(), b.raw());
    }

    #[test]
    fn fixed_str_cuts_at_a_character_boundary() {
        let s: FixedStr<4> = "aé€".into(); // 1 + 2 + 3 bytes
        assert_eq!(s.as_str(), "aé");
        let mut t: FixedStr<8> = FixedStr::new();
        write!(t, "{}-{}", 12, 345).unwrap();
        assert_eq!(&*t, "12-345");
        assert!(!t.push_str("xyz"));
        assert_eq!(t.as_str(), "12-345xy");
        t.clear();
        assert_eq!(t.raw(), &[0; 8]);
    }

    #[test]
    fn robot_array() {
        let id = |n| RobotId::new(n).unwrap();
        let mut a: RobotArray<f32> = RobotArray::new();
        assert_eq!(a.insert(id(3), 1.5), None);
        assert_eq!(a.insert(id(11), 2.5), None);
        assert_eq!(a.insert(id(3), 3.5), Some(1.5));
        assert_eq!(a.len(), 2);
        assert_eq!(a.get(id(3)), Some(&3.5));
        assert_eq!(a.get(id(4)), None);
        assert_eq!(a.iter().map(|(i, v)| (i.get(), *v)).collect::<Vec<_>>(), [(3, 3.5), (11, 2.5)]);
        for (_, v) in a.iter_mut() {
            *v *= 2.0;
        }
        assert_eq!(a.remove(id(3)), Some(7.0));
        assert_eq!(a.ids().map(RobotId::get).collect::<Vec<_>>(), [11]);
        assert_eq!(a.raw()[3], 0.0, "a removed slot is reset");
        assert_eq!(a.mask(), 1 << 11);
    }

    #[test]
    fn ring_overwrites_the_oldest() {
        let mut r: Ring<u32, 3> = Ring::new();
        assert_eq!(r.newest(), None);
        assert_eq!(r.push(1), None);
        assert_eq!(r.push(2), None);
        assert_eq!(r.push(3), None);
        assert_eq!(r.push(4), Some(1));
        assert_eq!(r.iter().copied().collect::<Vec<_>>(), [2, 3, 4]);
        assert_eq!((r.oldest(), r.newest(), r.get(1)), (Some(&2), Some(&4), Some(&3)));
        assert_eq!(r.pop_oldest(), Some(2));
        assert_eq!(r.len(), 2);
        assert_eq!(r.iter().rev().copied().collect::<Vec<_>>(), [4, 3]);
    }

    #[test]
    fn ring_items_change_in_place() {
        let mut r: Ring<u32, 3> = Ring::new();
        for pushed in 1..=5 {
            r.push(pushed);
            let seen: Vec<u32> = r.iter().copied().collect();
            assert_eq!(r.iter_mut().map(|item| *item).collect::<Vec<_>>(), seen);
            assert_eq!(
                r.iter_mut().rev().map(|item| *item).collect::<Vec<_>>(),
                r.iter().rev().copied().collect::<Vec<_>>()
            );
        }
        for item in r.iter_mut().rev().take(2) {
            *item += 10;
        }
        assert_eq!(r.iter().copied().collect::<Vec<_>>(), [3, 14, 15]);
    }
}

//! The original desktop owns the login. Additional compositor roots can
//! disappear independently, including while another user has the seat.

#[derive(Debug)]
pub struct Desktops<T> {
    roots: Vec<T>,
}

impl<T: PartialEq> Desktops<T> {
    pub const fn new() -> Self {
        Self { roots: Vec::new() }
    }

    pub fn register(&mut self, root: T) {
        if !self.roots.contains(&root) {
            self.roots.push(root);
        }
    }

    pub fn next(&self, current: &T) -> Option<&T> {
        let index = self.roots.iter().position(|root| root == current)?;
        (self.roots.len() > 1).then(|| &self.roots[(index + 1) % self.roots.len()])
    }

    pub fn primary(&self) -> Option<&T> {
        self.roots.first()
    }

    pub fn roots(&self) -> &[T] {
        &self.roots
    }

    pub fn remove(&mut self, root: &T) -> bool {
        if self.primary() == Some(root) {
            return true;
        }
        self.roots.retain(|r| r != root);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_preserves_roots_and_repeated_commits_do_not_reorder_them() {
        let mut set = Desktops::new();
        for id in [1, 2, 1, 3, 2] {
            set.register(id);
        }
        assert_eq!(set.next(&1), Some(&2));
        assert_eq!(set.next(&2), Some(&3));
        assert_eq!(set.next(&3), Some(&1));
        assert_eq!(set.next(&99), None);
    }

    #[test]
    fn only_primary_disconnect_ends_login_even_when_hidden() {
        let mut set = Desktops::new();
        for id in [10, 20, 30] {
            set.register(id);
        }
        assert!(!set.remove(&20));
        assert_eq!(set.next(&10), Some(&30));
        assert!(!set.remove(&30));
        assert_eq!(set.next(&10), None);
        assert!(set.remove(&10));
    }
}

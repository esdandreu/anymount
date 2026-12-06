use crate::domain::{Config, ConfigRepository};

pub struct MockConfigRepository<F>(pub F);

impl<F, I> ConfigRepository for MockConfigRepository<F>
where
    F: Fn() -> I,
    I: IntoIterator<Item = Config>,
{
    type Iter<'a>
        = I::IntoIter
    where
        Self: 'a;

    fn list(&self) -> Self::Iter<'_> {
        (self.0)().into_iter()
    }
}

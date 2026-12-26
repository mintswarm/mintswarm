//! The prefix walk: whether a path prefix's entry differs between the bundle's commit and another
//! commit, compared by mode and id down the prefix's segments, with the trees the bundle lacks
//! read from the object source.

use super::pack::Kind;
use super::{BundleError, ChangesBundle, Limit, ObjectId, ObjectSource, PathPrefix, object_id};

/// The mode of a tree entry that is a tree.
const TREE_MODE: &[u8] = b"40000";

/// A tree's entry: its mode as written, and its id.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Found {
    mode: Vec<u8>,
    id: ObjectId,
}

/// The entry named `name` in tree `body`, read as `<octal mode> <name>\0<20 bytes>` entries;
/// any fault is [`BundleError::Malformed`].
fn lookup(body: &[u8], name: &[u8]) -> Result<Option<Found>, BundleError> {
    let mut rest = body;
    let mut found = None;
    while !rest.is_empty() {
        let space = rest
            .iter()
            .position(|&b| b == b' ')
            .ok_or(BundleError::Malformed)?;
        let mode = &rest[..space];
        if mode.is_empty() || !mode.iter().all(|b| (b'0'..=b'7').contains(b)) {
            return Err(BundleError::Malformed);
        }
        rest = &rest[space + 1..];
        let nul = rest
            .iter()
            .position(|&b| b == 0)
            .ok_or(BundleError::Malformed)?;
        let entry_name = &rest[..nul];
        let id = rest.get(nul + 1..nul + 21).ok_or(BundleError::Malformed)?;
        if entry_name.is_empty() {
            return Err(BundleError::Malformed);
        }
        if found.is_none() && entry_name == name {
            found = Some(Found {
                mode: mode.to_vec(),
                id: ObjectId(super::digest_bytes(id)),
            });
        }
        rest = &rest[nul + 21..];
    }
    Ok(found)
}

/// The tree id of commit `body`, from its first line, `tree <40 hex>`.
fn commit_tree_line(body: &[u8]) -> Result<ObjectId, BundleError> {
    body.strip_prefix(b"tree ")
        .and_then(|rest| rest.get(..41))
        .and_then(|line| line.strip_suffix(b"\n"))
        .and_then(|hex| std::str::from_utf8(hex).ok())
        .and_then(ObjectId::from_hex)
        .ok_or(BundleError::Malformed)
}

impl ChangesBundle {
    /// Whether the entry at `prefix` differs between the bundle's commit and commit `other`,
    /// compared by mode and id, an absent entry included. Only each commit's own tree counts,
    /// so a merge is compared by its merged tree.
    ///
    /// The walk goes down the prefix in step on both sides, the other commit's side first, and
    /// stops at the first equal ids. An entry on the way that is missing or not a tree leaves its
    /// side with no entry from there on. A tree the bundle lacks is read from `source`: the tree
    /// itself, then the bundle's thin bases as trees, in pack order. The other side's trees are
    /// read first, so a bundle tree stored against one of them is resolved before it is looked
    /// for. A base the source does not give as a tree stays unread; a tree still missing is
    /// [`BundleError::MissingObject`], and no error is ever an answer of no difference.
    pub async fn prefix_differs(
        &mut self,
        other: &ObjectId,
        prefix: &PathPrefix,
        source: &impl ObjectSource,
    ) -> Result<bool, BundleError> {
        let other_root = self.commit_tree(other, source).await?;
        let (_, commit) = self
            .pack
            .get(&self.commit)
            .ok_or(BundleError::MissingObject(self.commit))?;
        let own_root = commit_tree_line(commit)?;
        let segments: Vec<&[u8]> = prefix.segments().collect();
        let (last, parents) = segments.split_last().ok_or(BundleError::Malformed)?;
        let mut sides = (Some(other_root), Some(own_root));
        for segment in parents {
            if sides.0 == sides.1 {
                return Ok(false);
            }
            let (theirs, ours) = self.entries(sides, segment, source).await?;
            let tree = |found: Option<Found>| found.filter(|f| f.mode == TREE_MODE).map(|f| f.id);
            sides = (tree(theirs), tree(ours));
        }
        if sides.0 == sides.1 {
            return Ok(false);
        }
        let (theirs, ours) = self.entries(sides, last, source).await?;
        Ok(theirs != ours)
    }

    /// The entries named `name` in the two sides' trees, the other side's read first.
    async fn entries(
        &mut self,
        (theirs, ours): (Option<ObjectId>, Option<ObjectId>),
        name: &[u8],
        source: &impl ObjectSource,
    ) -> Result<(Option<Found>, Option<Found>), BundleError> {
        let theirs = match theirs {
            Some(id) => self.entry(id, name, source).await?,
            None => None,
        };
        let ours = match ours {
            Some(id) => self.entry(id, name, source).await?,
            None => None,
        };
        Ok((theirs, ours))
    }

    /// The entry named `name` in tree `id`.
    async fn entry(
        &mut self,
        id: ObjectId,
        name: &[u8],
        source: &impl ObjectSource,
    ) -> Result<Option<Found>, BundleError> {
        self.find_tree(id, source).await?;
        let (_, body) = self.pack.get(&id).ok_or(BundleError::MissingObject(id))?;
        lookup(body, name)
    }

    /// The tree id of commit `id`: from the bundle when it holds the commit, otherwise from the
    /// source.
    async fn commit_tree(
        &mut self,
        id: &ObjectId,
        source: &impl ObjectSource,
    ) -> Result<ObjectId, BundleError> {
        match self.pack.get(id) {
            Some((Kind::Commit, body)) => return commit_tree_line(body),
            Some((Kind::Tree, _)) => return Err(BundleError::Malformed),
            None => {}
        }
        self.count_read()?;
        source
            .commit_tree(id)
            .await
            .map_err(BundleError::Source)?
            .ok_or(BundleError::MissingObject(*id))
    }

    /// Makes sure the pack holds tree `id`, reading it or the thin bases from the source.
    async fn find_tree(
        &mut self,
        id: ObjectId,
        source: &impl ObjectSource,
    ) -> Result<(), BundleError> {
        loop {
            match self.pack.kind(&id) {
                Some(Kind::Tree) => return Ok(()),
                Some(Kind::Commit) => return Err(BundleError::Malformed),
                None => {}
            }
            let next = if self.tried.contains(&id) {
                self.next_base()
            } else {
                Some(id)
            };
            let Some(next) = next else {
                return Err(BundleError::MissingObject(id));
            };
            self.source_tree(next, source).await?;
        }
    }

    /// The thin base to ask the source for next: the first in pack order still waited on and
    /// not asked for yet. A base that is neither never becomes one again, so the search goes on
    /// from where the last one stopped, and the thin bases are passed over once per bundle.
    fn next_base(&mut self) -> Option<ObjectId> {
        let thin = self.pack.thin_bases();
        while let Some(base) = thin.get(self.next_thin) {
            if self.pack.waits_on(base) && !self.tried.contains(base) {
                return Some(*base);
            }
            self.next_thin += 1;
        }
        None
    }

    /// Asks the source for tree `id`, once per bundle, and adds it when given.
    async fn source_tree(
        &mut self,
        id: ObjectId,
        source: &impl ObjectSource,
    ) -> Result<(), BundleError> {
        self.tried.insert(id);
        self.count_read()?;
        let Some(body) = source.tree(&id).await.map_err(BundleError::Source)? else {
            return Ok(());
        };
        if body.len() as u64 > self.limits.object {
            return Err(BundleError::TooLarge(Limit::Object));
        }
        if object_id("tree", &body) != id {
            return Err(BundleError::BadSourceObject(id));
        }
        self.pack.add_tree(id, body)
    }

    /// Counts one more source read, or [`BundleError::TooLarge`] past the limit.
    fn count_read(&mut self) -> Result<(), BundleError> {
        if self.source_reads >= self.limits.source_reads {
            return Err(BundleError::TooLarge(Limit::SourceReads));
        }
        self.source_reads += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::future::{Future, ready};
    use std::pin::pin;
    use std::sync::Mutex;
    use std::task::{Context, Poll, Waker};

    use super::super::pack::testing::{Entry, bundle, delta, tree};
    use crate::bundle::{
        BundleError, ChangesBundle, Limit, Limits, ObjectId, ObjectSource, PathPrefix, object_id,
    };
    use crate::hosting::RepoReadError;

    /// A source of commits and trees by id that logs every call.
    #[derive(Default)]
    struct Source {
        commits: HashMap<ObjectId, ObjectId>,
        trees: HashMap<ObjectId, Vec<u8>>,
        calls: Mutex<Vec<String>>,
    }

    impl Source {
        fn with_tree(mut self, body: &[u8]) -> Self {
            self.trees.insert(object_id("tree", body), body.to_vec());
            self
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl ObjectSource for Source {
        fn commit_tree(
            &self,
            commit: &ObjectId,
        ) -> impl Future<Output = Result<Option<ObjectId>, RepoReadError>> + Send {
            self.calls
                .lock()
                .unwrap()
                .push(format!("commit_tree({commit})"));
            ready(Ok(self.commits.get(commit).copied()))
        }

        fn tree(
            &self,
            tree: &ObjectId,
        ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send {
            self.calls.lock().unwrap().push(format!("tree({tree})"));
            ready(Ok(self.trees.get(tree).cloned()))
        }
    }

    fn poll_once<F: Future>(future: F) -> F::Output {
        let mut cx = Context::from_waker(Waker::noop());
        match pin!(future).poll(&mut cx) {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("the source's futures are ready"),
        }
    }

    fn assert_send<T: Send>(_: T) {}

    fn blob(text: &str) -> ObjectId {
        object_id("blob", text.as_bytes())
    }

    fn commit(tree: ObjectId) -> Vec<u8> {
        format!("tree {tree}\nauthor a <a@b> 0 +0000\n\nmessage\n").into_bytes()
    }

    /// A root tree with `.github/workflows/ci.yml` of `ci` and a `src` blob of `src`, and its
    /// `.github` and `workflows` trees.
    fn roots(ci: &str, src: &str) -> [Vec<u8>; 3] {
        let workflows = tree(&[("100644", "ci.yml", blob(ci))]);
        let github = tree(&[("40000", "workflows", object_id("tree", &workflows))]);
        let root = tree(&[
            ("40000", ".github", object_id("tree", &github)),
            ("100644", "src", blob(src)),
        ]);
        [root, github, workflows]
    }

    fn header(commit: &[u8]) -> String {
        format!("{} refs/heads/job\n", object_id("commit", commit))
    }

    fn workflows() -> PathPrefix {
        PathPrefix::parse(".github/workflows/").unwrap()
    }

    fn id(body: &[u8]) -> ObjectId {
        object_id("tree", body)
    }

    #[test]
    fn a_thin_base_the_source_lacks_is_skipped() {
        // The other commit, whole in the pack, on root `other`.
        let [other, other_github, other_workflows] = roots("a", "a");
        let other_commit = commit(id(&other));
        // The needed root `needed` is a REF delta on tree base `base_tree`, not on the other
        // side's path; a REF delta on blob base `base_blob` comes first in pack order.
        let [needed, ..] = roots("a", "b");
        let base_tree = tree(&[("100644", "unrelated", blob("x"))]);
        let base_blob = blob("a blob");
        let own_commit = commit(id(&needed));
        let entries = [
            Entry::Ref(base_blob, delta(b"a blob", b"another blob")),
            Entry::Ref(id(&base_tree), delta(&base_tree, &needed)),
            Entry::Whole(1, own_commit.clone()),
            Entry::Whole(1, other_commit.clone()),
            Entry::Whole(2, other.clone()),
            Entry::Whole(2, other_github),
            Entry::Whole(2, other_workflows),
        ];
        let mut read = ChangesBundle::read(&bundle(&header(&own_commit), &entries)).unwrap();
        assert_eq!(read.thin_bases(), [base_blob, id(&base_tree)]);
        let source = Source::default().with_tree(&base_tree);
        let other_id = object_id("commit", &other_commit);
        // The `.github` trees of both sides are the other side's, and so are equal.
        assert_eq!(
            poll_once(read.prefix_differs(&other_id, &workflows(), &source)),
            Ok(false)
        );
        assert_eq!(
            source.calls(),
            [
                format!("tree({})", id(&needed)),
                format!("tree({base_blob})"),
                format!("tree({})", id(&base_tree)),
            ]
        );
    }

    #[test]
    fn the_other_sides_tree_ids_are_tried_first() {
        let [base_root, base_github, base_workflows] = roots("a", "a");
        let [root, github, workflows_tree] = roots("b", "a");
        let own_commit = commit(id(&root));
        let elsewhere = tree(&[("100644", "x", blob("x"))]);
        let entries = [
            Entry::Ref(id(&elsewhere), delta(&elsewhere, b"unrelated")),
            Entry::Ref(id(&base_root), delta(&base_root, &root)),
            Entry::Ref(id(&base_github), delta(&base_github, &github)),
            Entry::Ref(id(&base_workflows), delta(&base_workflows, &workflows_tree)),
            Entry::Whole(1, own_commit.clone()),
        ];
        let mut read = ChangesBundle::read(&bundle(&header(&own_commit), &entries)).unwrap();
        let other = ObjectId::new([7; 20]);
        let mut source = Source::default()
            .with_tree(&base_root)
            .with_tree(&base_github)
            .with_tree(&base_workflows);
        // The prefix's own entry, `workflows`, is compared by its id: its tree is never read.
        source.commits.insert(other, id(&base_root));
        assert_eq!(
            poll_once(read.prefix_differs(&other, &workflows(), &source)),
            Ok(true)
        );
        assert_eq!(
            source.calls(),
            [
                format!("commit_tree({other})"),
                format!("tree({})", id(&base_root)),
                format!("tree({})", id(&base_github)),
            ]
        );
    }

    #[test]
    fn a_source_tree_with_the_wrong_hash_is_refused() {
        let [root, ..] = roots("b", "a");
        let own_commit = commit(id(&root));
        let entries = [Entry::Whole(1, own_commit.clone()), Entry::Whole(2, root)];
        let mut read = ChangesBundle::read(&bundle(&header(&own_commit), &entries)).unwrap();
        let other = ObjectId::new([7; 20]);
        let asked = ObjectId::new([8; 20]);
        let mut source = Source::default();
        source.commits.insert(other, asked);
        source.trees.insert(asked, roots("a", "a")[0].clone());
        assert_eq!(
            poll_once(read.prefix_differs(&other, &workflows(), &source)),
            Err(BundleError::BadSourceObject(asked))
        );
    }

    #[test]
    fn a_missing_tree_is_an_error_never_no() {
        let [root, ..] = roots("b", "a");
        let own_commit = commit(id(&root));
        let entries = [Entry::Whole(1, own_commit.clone()), Entry::Whole(2, root)];
        let mut read = ChangesBundle::read(&bundle(&header(&own_commit), &entries)).unwrap();
        let other = ObjectId::new([7; 20]);
        let mut source = Source::default();
        assert_eq!(
            poll_once(read.prefix_differs(&other, &workflows(), &source)),
            Err(BundleError::MissingObject(other))
        );
        let asked = ObjectId::new([8; 20]);
        source.commits.insert(other, asked);
        assert_eq!(
            poll_once(read.prefix_differs(&other, &workflows(), &source)),
            Err(BundleError::MissingObject(asked))
        );
    }

    #[test]
    fn the_source_read_cap_is_too_large() {
        let [base_root, ..] = roots("a", "a");
        let [root, ..] = roots("b", "a");
        let own_commit = commit(id(&root));
        let entries = [
            Entry::Ref(id(&base_root), delta(&base_root, &root)),
            Entry::Whole(1, own_commit.clone()),
        ];
        let mut limits = Limits::FIXED;
        limits.source_reads = 1;
        let bytes = bundle(&header(&own_commit), &entries);
        let mut read = ChangesBundle::read_with(&bytes, limits).unwrap();
        let other = ObjectId::new([7; 20]);
        let mut source = Source::default().with_tree(&base_root);
        source.commits.insert(other, id(&base_root));
        assert_eq!(
            poll_once(read.prefix_differs(&other, &workflows(), &source)),
            Err(BundleError::TooLarge(Limit::SourceReads))
        );
    }

    #[test]
    fn a_merge_commit_is_compared_by_its_own_tree() {
        // The merge's first parent changed the workflow; its tree is the second parent's.
        let [first, first_github, first_workflows] = roots("changed", "a");
        let [second, second_github, second_workflows] = roots("a", "b");
        let first_commit = commit(id(&first));
        let second_commit = commit(id(&second));
        let merge = format!(
            "tree {}\nparent {}\nparent {}\nauthor a <a@b> 0 +0000\n\nmerge\n",
            id(&second),
            object_id("commit", &first_commit),
            object_id("commit", &second_commit),
        )
        .into_bytes();
        let entries = [
            Entry::Whole(1, merge.clone()),
            Entry::Whole(1, first_commit.clone()),
            Entry::Whole(1, second_commit.clone()),
            Entry::Whole(2, first),
            Entry::Whole(2, first_github),
            Entry::Whole(2, first_workflows),
            Entry::Whole(2, second),
            Entry::Whole(2, second_github),
            Entry::Whole(2, second_workflows),
        ];
        let mut read = ChangesBundle::read(&bundle(&header(&merge), &entries)).unwrap();
        let source = Source::default();
        let first_id = object_id("commit", &first_commit);
        let second_id = object_id("commit", &second_commit);
        assert_eq!(
            poll_once(read.prefix_differs(&first_id, &workflows(), &source)),
            Ok(true)
        );
        assert_eq!(
            poll_once(read.prefix_differs(&second_id, &workflows(), &source)),
            Ok(false)
        );
        assert!(source.calls().is_empty());
    }

    #[test]
    fn the_walk_is_send() {
        let [root, ..] = roots("b", "a");
        let own_commit = commit(id(&root));
        let entries = [Entry::Whole(1, own_commit.clone()), Entry::Whole(2, root)];
        let mut read = ChangesBundle::read(&bundle(&header(&own_commit), &entries)).unwrap();
        let source = Source::default();
        let prefix = workflows();
        assert_send(read.prefix_differs(&ObjectId::new([7; 20]), &prefix, &source));
    }

    #[test]
    fn trees_parse_strictly() {
        let good = tree(&[("100644", "a", blob("a"))]);
        assert!(super::lookup(&good, b"a").unwrap().is_some());
        let mut short = good.clone();
        short.pop();
        let cases: [&[u8]; 4] = [&short, b"100644 a", b"10x644 a\0", b" a\0"];
        for body in cases {
            assert_eq!(super::lookup(body, b"a"), Err(BundleError::Malformed));
        }
        assert_eq!(
            super::lookup(&tree(&[("100644", "", blob("a"))]), b"a"),
            Err(BundleError::Malformed)
        );
    }
}

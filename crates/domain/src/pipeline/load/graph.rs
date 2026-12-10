//! Cycles in a directed graph with labelled edges: one witness cycle per strongly connected
//! component that has one, found without recursion.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// The cycles of the graph over `nodes` whose edges from a node are `edges(node)`, each a target
/// and the edge's label. An edge whose target is not in `nodes` is ignored.
///
/// Returns one elementary witness cycle per strongly connected component that holds a cycle
/// (more than one node, or a self-edge): the shortest cycle through the component's smallest
/// node, as each node on it and the label of the edge it leaves by, starting at that node.
/// Cycles are ordered by their first node. The search is Tarjan's, run with an explicit stack.
pub fn cycles<N: Ord + Clone, E: Clone>(
    nodes: impl IntoIterator<Item = N>,
    edges: impl Fn(&N) -> Vec<(E, N)>,
) -> Vec<Vec<(N, E)>> {
    let index: BTreeMap<N, usize> = nodes
        .into_iter()
        .map(|node| (node, 0))
        .collect::<BTreeMap<_, _>>()
        .into_keys()
        .enumerate()
        .map(|(at, node)| (node, at))
        .collect();
    let names: Vec<&N> = index.keys().collect();
    let adjacent: Vec<Vec<(E, usize)>> = names
        .iter()
        .map(|node| {
            edges(node)
                .into_iter()
                .filter_map(|(label, target)| index.get(&target).map(|&to| (label, to)))
                .collect()
        })
        .collect();
    let mut found: Vec<Vec<(N, E)>> = components(&adjacent)
        .into_iter()
        .filter_map(|component| witness(&adjacent, &component))
        .map(|cycle| {
            cycle
                .into_iter()
                .map(|(node, label)| (names[node].clone(), label))
                .collect()
        })
        .collect();
    found.sort_by(|a: &Vec<(N, E)>, b: &Vec<(N, E)>| a[0].0.cmp(&b[0].0));
    found
}

/// The strongly connected components of `adjacent`, each its nodes, by Tarjan's algorithm with
/// an explicit stack in place of recursion.
fn components<E>(adjacent: &[Vec<(E, usize)>]) -> Vec<Vec<usize>> {
    const UNSEEN: usize = usize::MAX;
    let count = adjacent.len();
    let mut order = vec![UNSEEN; count];
    let mut low = vec![0; count];
    let mut on_stack = vec![false; count];
    let mut stack: Vec<usize> = Vec::new();
    let mut next = 0;
    let mut found = Vec::new();
    // Each frame: a node and the index of the next edge of it to follow.
    let mut frames: Vec<(usize, usize)> = Vec::new();
    for root in 0..count {
        if order[root] != UNSEEN {
            continue;
        }
        frames.push((root, 0));
        order[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some(frame) = frames.last_mut() {
            let node = frame.0;
            if let Some((_, target)) = adjacent[node].get(frame.1) {
                let target = *target;
                frame.1 += 1;
                if order[target] == UNSEEN {
                    order[target] = next;
                    low[target] = next;
                    next += 1;
                    stack.push(target);
                    on_stack[target] = true;
                    frames.push((target, 0));
                } else if on_stack[target] {
                    low[node] = low[node].min(order[target]);
                }
                continue;
            }
            frames.pop();
            if let Some(&(parent, _)) = frames.last() {
                low[parent] = low[parent].min(low[node]);
            }
            if low[node] == order[node] {
                let mut component = Vec::new();
                while let Some(member) = stack.pop() {
                    on_stack[member] = false;
                    component.push(member);
                    if member == node {
                        break;
                    }
                }
                found.push(component);
            }
        }
    }
    found
}

/// The shortest cycle through the smallest node of `component`, inside it, as each node and the
/// label of the edge it leaves by; `None` when the component holds no cycle.
fn witness<E: Clone>(adjacent: &[Vec<(E, usize)>], component: &[usize]) -> Option<Vec<(usize, E)>> {
    let start = *component.iter().min()?;
    let inside: BTreeSet<usize> = component.iter().copied().collect();
    // The edge each node was first reached by: its source and the edge's index there.
    let mut reached: BTreeMap<usize, (usize, usize)> = BTreeMap::new();
    let mut queue = VecDeque::from([start]);
    while let Some(node) = queue.pop_front() {
        for (at, (_, target)) in adjacent[node].iter().enumerate() {
            if *target == start {
                let mut cycle = vec![(node, adjacent[node][at].0.clone())];
                let mut current = node;
                while current != start {
                    let (from, edge) = reached[&current];
                    cycle.push((from, adjacent[from][edge].0.clone()));
                    current = from;
                }
                cycle.reverse();
                return Some(cycle);
            }
            if inside.contains(target) && !reached.contains_key(target) {
                reached.insert(*target, (node, at));
                queue.push_back(*target);
            }
        }
    }
    None
}

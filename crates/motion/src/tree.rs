//! 进程树：基于按 pid 排序的扁平列表构建的 CSR（压缩邻接表）结构。
//!
//! 不为每个节点单独分配内存，重建时复用全部缓冲区；节点用进程列表中的下标表示。

use crate::model::ProcessSample;

const NONE: u32 = u32::MAX;

#[derive(Debug, Default, Clone)]
pub struct ProcessTree {
    parent: Vec<u32>,
    /// `children[offsets[i]..offsets[i+1]]` 为节点 i 的子节点。
    offsets: Vec<u32>,
    children: Vec<u32>,
    roots: Vec<u32>,
    cursor: Vec<u32>,
}

impl ProcessTree {
    /// `procs` 必须按 pid 升序。复杂度 O(n log n)。
    pub fn rebuild(&mut self, procs: &[ProcessSample]) {
        let n = procs.len();
        self.parent.clear();
        self.roots.clear();
        self.offsets.clear();
        self.offsets.resize(n + 1, 0);

        for (i, p) in procs.iter().enumerate() {
            let parent = if p.ppid == p.pid {
                None
            } else {
                procs.binary_search_by_key(&p.ppid, |q| q.pid).ok()
            };
            match parent {
                Some(j) => {
                    self.parent.push(j as u32);
                    self.offsets[j + 1] += 1;
                }
                None => {
                    self.parent.push(NONE);
                    self.roots.push(i as u32);
                }
            }
        }
        for i in 0..n {
            self.offsets[i + 1] += self.offsets[i];
        }

        self.children.clear();
        self.children.resize(self.offsets[n] as usize, 0);
        self.cursor.clear();
        self.cursor.extend_from_slice(&self.offsets[..n]);
        for (i, &p) in self.parent.iter().enumerate() {
            if p != NONE {
                let c = &mut self.cursor[p as usize];
                self.children[*c as usize] = i as u32;
                *c += 1;
            }
        }
    }

    pub fn len(&self) -> usize {
        self.parent.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parent.is_empty()
    }

    /// 没有父进程（或父进程不可见）的节点，按 pid 升序。
    pub fn roots(&self) -> &[u32] {
        &self.roots
    }

    pub fn children(&self, idx: usize) -> &[u32] {
        &self.children[self.offsets[idx] as usize..self.offsets[idx + 1] as usize]
    }

    pub fn parent(&self, idx: usize) -> Option<usize> {
        match self.parent[idx] {
            NONE => None,
            p => Some(p as usize),
        }
    }

    /// 深度优先前序遍历，产出 `(深度, 下标)`，适合直接渲染缩进树。
    pub fn depth_first(&self) -> DepthFirst<'_> {
        let mut stack = Vec::with_capacity(64);
        stack.extend(self.roots.iter().rev().map(|&r| (0u32, r)));
        DepthFirst { tree: self, stack }
    }
}

pub struct DepthFirst<'a> {
    tree: &'a ProcessTree,
    stack: Vec<(u32, u32)>,
}

impl Iterator for DepthFirst<'_> {
    type Item = (usize, usize);

    fn next(&mut self) -> Option<Self::Item> {
        let (depth, idx) = self.stack.pop()?;
        let kids = self.tree.children(idx as usize);
        self.stack
            .extend(kids.iter().rev().map(|&c| (depth + 1, c)));
        Some((depth as usize, idx as usize))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, ppid: u32) -> ProcessSample {
        ProcessSample {
            pid,
            ppid,
            ..Default::default()
        }
    }

    #[test]
    fn builds_tree() {
        let procs = [
            p(1, 0),
            p(2, 0),
            p(10, 1),
            p(11, 1),
            p(12, 10),
            p(20, 2),
            p(99, 7),
        ];
        let mut t = ProcessTree::default();
        t.rebuild(&procs);
        assert_eq!(t.roots(), &[0, 1, 6]);
        assert_eq!(t.children(0), &[2, 3]);
        assert_eq!(t.children(2), &[4]);
        assert_eq!(t.parent(4), Some(2));
        let order: Vec<_> = t.depth_first().map(|(d, i)| (d, procs[i].pid)).collect();
        assert_eq!(
            order,
            [(0, 1), (1, 10), (2, 12), (1, 11), (0, 2), (1, 20), (0, 99)]
        );
    }
}

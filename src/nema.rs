//! Minimal, strict subset of .NEMA graph grammar for typed dependency edges.
//! Not a full implementation of the upstream .NEMA language.
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Dependency { pub from: String, pub edge_id: String, pub to: String, pub label: String }

/// Result of parallel scheduling: ready batches, conflicts (tasks writing same file), and blocked tasks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ScheduleResult {
    /// Tasks grouped by batch (topological layer), each batch can run in parallel.
    pub batches: Vec<Vec<String>>,
    /// Conflicts: tasks that write to the same file within a batch.
    pub conflicts: Vec<Conflict>,
    /// Tasks that cannot be scheduled due to missing/cancelled/proposed dependencies.
    pub blocked: Vec<BlockedTask>,
}

/// A conflict group: multiple tasks writing to the same file in the same batch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Conflict {
    /// The file path that has conflicting writes.
    pub file: String,
    /// Task IDs that write to this file in the same batch.
    pub tasks: Vec<String>,
    /// The batch index where this conflict occurs.
    pub batch_index: usize,
}

/// A task that is blocked from scheduling with the reason.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BlockedTask {
    pub task_id: String,
    pub reason: String,
}

/// Task write target for conflict detection.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WriteTarget {
    pub task_id: String,
    pub file: String,
}

pub fn parse_graph_edges(input: &str) -> Result<Vec<Dependency>> {
    if input.contains('\t') || input.contains('\u{3000}') { bail!("NEMA requires ASCII U+0020 spaces"); }
    let mut graph=false; let mut edges=Vec::new(); let mut nodes=HashSet::new();
    for (i,line) in input.lines().enumerate() {
        if let Some(header)=line.strip_prefix(" \\") {
            let mut s=header;
            graph=s.starts_with('>');
            if graph {s=&s[1..];}
            else if s.starts_with('?') {s=&s[1..];}
            let p:Vec<_>=s.split(' ').collect();
            if p.len()!=2 || p[0].parse::<u64>().is_err() || p[1].parse::<u64>().is_err() {
                bail!("bad NEMA domain header on line {}",i+1);
            }
            continue;
        }
        if !graph || line.is_empty() || line.starts_with(' ') { continue; }
        let parts:Vec<_>=line.split(' ').collect();
        if parts.len()<2 { bail!("malformed graph row {}",i+1); }
        let token=parts[0];
        if let Some(a)=token.find('>') {
            let left=&token[..a]; let rest=&token[a+1..];
            let b=rest.find('>').ok_or_else(||anyhow::anyhow!("malformed edge {}",i+1))?;
            let edge_id=&rest[..b]; let right=&rest[b+1..];
            if left.is_empty()||right.is_empty()||edge_id.is_empty()||right.contains('>') {
                bail!("invalid graph edge {}",i+1);
            }
            edges.push(Dependency{from:left.into(),edge_id:edge_id.into(),to:right.into(),label:parts[1..].join(" ")});
        } else if !token.contains('<') && !token.contains('=') { nodes.insert(token.to_string()); }
        else { bail!("only directed > graph edges supported in runtime v0.1"); }
    }
    for edge in &edges {
        if !nodes.contains(&edge.from)||!nodes.contains(&edge.to) {
            bail!("edge {} refers to undeclared node",edge.edge_id);
        }
    }
    Ok(edges)
}

pub fn topo_batches(nodes: &[String], edges: &[Dependency]) -> Result<Vec<Vec<String>>> {
    use std::collections::{BTreeMap,BTreeSet};
    let mut degrees:BTreeMap<String,usize>=nodes.iter().cloned().map(|n|(n,0)).collect();
    let mut adj:BTreeMap<String,Vec<String>>=BTreeMap::new();
    for e in edges {
        if !degrees.contains_key(&e.from)||!degrees.contains_key(&e.to) {bail!("unknown node");}
        *degrees.get_mut(&e.to).unwrap()+=1;
        adj.entry(e.from.clone()).or_default().push(e.to.clone());
    }
    let mut pending:BTreeSet<String>=degrees.keys().cloned().collect();
    let mut result=Vec::new();
    while !pending.is_empty() {
        let ready:Vec<String>=pending.iter().filter(|n|degrees[*n]==0).cloned().collect();
        if ready.is_empty(){ bail!("dependency cycle"); }
        for n in &ready { pending.remove(n); for d in adj.get(n).into_iter().flatten(){ *degrees.get_mut(d).unwrap()-=1; } }
        result.push(ready);
    }
    Ok(result)
}

/// Schedule tasks with conflict detection for parallel execution.
/// 
/// - `nodes`: All task IDs
/// - `edges`: Dependency edges (from -> to)
/// - `write_targets`: Each task's write target file (for conflict detection)
/// - `blocked_tasks`: Pre-blocked tasks (e.g., cancelled, proposed dependencies)
/// 
/// Returns batches of tasks that can run in parallel, conflicts within batches, and blocked tasks.
pub fn schedule_with_conflicts(
    nodes: &[String],
    edges: &[Dependency],
    write_targets: &[WriteTarget],
    blocked_tasks: &[BlockedTask],
) -> Result<ScheduleResult> {
    // First, check for cycles in the full graph
    topo_batches(nodes, edges)?;

    let mut blocked_set: BTreeSet<String> = blocked_tasks.iter().map(|b| b.task_id.clone()).collect();
    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut degrees: BTreeMap<String, usize> = nodes.iter().cloned().map(|n| (n, 0)).collect();

    for e in edges {
        if !degrees.contains_key(&e.from) || !degrees.contains_key(&e.to) {
            bail!("unknown node");
        }
        *degrees.get_mut(&e.to).unwrap() += 1;
        adj.entry(e.from.clone()).or_default().push(e.to.clone());
    }

    // Propagate blocked status: tasks depending on blocked tasks are also blocked
    let mut changed = true;
    while changed {
        changed = false;
        for e in edges {
            if blocked_set.contains(&e.from) && !blocked_set.contains(&e.to) {
                blocked_set.insert(e.to.clone());
                changed = true;
            }
        }
    }

    // Build write target map
    let write_map: BTreeMap<String, String> = write_targets
        .iter()
        .map(|wt| (wt.task_id.clone(), wt.file.clone()))
        .collect();

    // Kahn's algorithm with conflict detection
    let mut pending: BTreeSet<String> = degrees.keys().cloned().collect();
    let mut batches = Vec::new();
    let mut conflicts = Vec::new();

    while !pending.is_empty() {
        // Get ready tasks (in-degree 0 and not blocked)
        let ready: Vec<String> = pending
            .iter()
            .filter(|n| degrees[*n] == 0 && !blocked_set.contains(*n))
            .cloned()
            .collect();

        if ready.is_empty() {
            // Check if all remaining are blocked
            let all_blocked: bool = pending.iter().all(|n| blocked_set.contains(n));
            if all_blocked {
                break;
            }
            bail!("dependency cycle or all remaining tasks blocked");
        }

        // Detect conflicts in this batch
        let mut file_to_tasks: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for task in &ready {
            if let Some(file) = write_map.get(task) {
                file_to_tasks.entry(file.clone()).or_default().push(task.clone());
            }
        }

        let batch_index = batches.len();
        for (file, tasks) in file_to_tasks {
            if tasks.len() >= 2 {
                conflicts.push(Conflict {
                    file,
                    tasks: tasks.clone(),
                    batch_index,
                });
            }
        }

        // Add batch
        batches.push(ready.clone());

        // Remove ready tasks and update degrees
        for n in &ready {
            pending.remove(n);
            for d in adj.get(n).into_iter().flatten() {
                *degrees.get_mut(d).unwrap() -= 1;
            }
        }
    }

    // Collect final blocked tasks
    let original_blocked: BTreeSet<String> = blocked_tasks.iter().map(|b| b.task_id.clone()).collect();
    let final_blocked: Vec<BlockedTask> = blocked_set
        .iter()
        .filter(|id| !original_blocked.contains(*id))
        .map(|id| BlockedTask {
            task_id: id.clone(),
            reason: "blocked by dependency".to_string(),
        })
        .chain(blocked_tasks.iter().cloned())
        .collect();

    Ok(ScheduleResult {
        batches,
        conflicts,
        blocked: final_blocked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn ut_nema_01_graph() {
        let s=" \\>3 1\nA Requirement\nB Design\nC Test\nA>E1>B Depends\nB>E2>C Depends";
        let edges=parse_graph_edges(s).unwrap();
        assert_eq!(edges.len(),2);
        let batches=topo_batches(&["A".into(),"B".into(),"C".into()],&edges).unwrap();
        assert_eq!(batches,vec![vec!["A"],vec!["B"],vec!["C"]]);
    }
    #[test] fn ut_nema_02_parallel() {
        let edges=vec![Dependency{from:"A".into(),edge_id:"E".into(),to:"C".into(),label:"dep".into()}];
        assert_eq!(topo_batches(&["A".into(),"B".into(),"C".into()],&edges).unwrap()[0],vec!["A","B"]);
    }
    #[test] fn ut_nema_03_cycle_reject() {
        let edges=vec![Dependency{from:"A".into(),edge_id:"X".into(),to:"B".into(),label:"".into()},Dependency{from:"B".into(),edge_id:"Y".into(),to:"A".into(),label:"".into()}];
        assert!(topo_batches(&["A".into(),"B".into()],&edges).is_err());
    }
    #[test] fn ut_nema_04_tab_reject() {assert!(parse_graph_edges(" \\>1 1\nA\tNode").is_err());}

    #[test] fn ut_schedule_with_conflicts_parallel_no_conflict() {
        let nodes = vec!["A".into(), "B".into(), "C".into()];
        let edges = vec![Dependency{from:"A".into(),edge_id:"E1".into(),to:"C".into(),label:"dep".into()}];
        let write_targets = vec![
            WriteTarget{task_id:"A".into(),file:"file1.txt".into()},
            WriteTarget{task_id:"B".into(),file:"file2.txt".into()},
            WriteTarget{task_id:"C".into(),file:"file3.txt".into()},
        ];
        let result = schedule_with_conflicts(&nodes, &edges, &write_targets, &[]).unwrap();
        assert_eq!(result.batches.len(), 2);
        assert_eq!(result.batches[0], vec!["A", "B"]);
        assert_eq!(result.batches[1], vec!["C"]);
        assert!(result.conflicts.is_empty());
    }

    #[test] fn ut_schedule_with_conflicts_detects_conflict() {
        let nodes = vec!["A".into(), "B".into()];
        let edges = vec![];
        let write_targets = vec![
            WriteTarget{task_id:"A".into(),file:"same.txt".into()},
            WriteTarget{task_id:"B".into(),file:"same.txt".into()},
        ];
        let result = schedule_with_conflicts(&nodes, &edges, &write_targets, &[]).unwrap();
        assert_eq!(result.batches.len(), 1);
        assert_eq!(result.batches[0], vec!["A", "B"]);
        assert_eq!(result.conflicts.len(), 1);
        assert_eq!(result.conflicts[0].file, "same.txt");
        assert_eq!(result.conflicts[0].tasks, vec!["A", "B"]);
    }

    #[test] fn ut_schedule_with_conflicts_blocked_propagation() {
        let nodes = vec!["A".into(), "B".into(), "C".into()];
        let edges = vec![
            Dependency{from:"A".into(),edge_id:"E1".into(),to:"B".into(),label:"dep".into()},
            Dependency{from:"B".into(),edge_id:"E2".into(),to:"C".into(),label:"dep".into()},
        ];
        let write_targets = vec![
            WriteTarget{task_id:"A".into(),file:"a.txt".into()},
            WriteTarget{task_id:"B".into(),file:"b.txt".into()},
            WriteTarget{task_id:"C".into(),file:"c.txt".into()},
        ];
        let blocked = vec![BlockedTask{task_id:"A".into(), reason:"cancelled".into()}];
        let result = schedule_with_conflicts(&nodes, &edges, &write_targets, &blocked).unwrap();
        // A is blocked, so B and C should also be blocked (transitive)
        assert!(result.blocked.iter().any(|b| b.task_id == "A"));
        assert!(result.blocked.iter().any(|b| b.task_id == "B"));
        assert!(result.blocked.iter().any(|b| b.task_id == "C"));
        assert!(result.batches.is_empty());
    }

    #[test] fn ut_schedule_with_conflicts_cycle_rejected() {
        let nodes = vec!["A".into(), "B".into()];
        let edges = vec![
            Dependency{from:"A".into(),edge_id:"E1".into(),to:"B".into(),label:"dep".into()},
            Dependency{from:"B".into(),edge_id:"E2".into(),to:"A".into(),label:"dep".into()},
        ];
        let write_targets = vec![];
        let result = schedule_with_conflicts(&nodes, &edges, &write_targets, &[]);
        assert!(result.is_err());
    }
}
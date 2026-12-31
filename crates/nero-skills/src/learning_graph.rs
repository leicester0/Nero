//! Bounded, pure relationship/density primitive over caller-supplied opaque
//! numeric metadata. Not a file scanner, code graph, learning system, or
//! plugin adapter. No skill names, memory text, provenance discovery or I/O.
//!
//! This is a library primitive only, not registered as an agent tool or
//! exposed by native web/desktop surfaces.
use std::collections::{HashMap,HashSet};

pub const MAX_GRAPH_NODES:usize=128;
pub const MAX_NODE_RELATIONS:usize=64;
pub const MAX_GRAPH_RELATIONS:usize=4096;

/// Caller-provided opaque identifiers and declared relationships only.
/// Both booleans are caller-supplied; the primitive infers no provenance.
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct GraphNode{
    pub id:u32,
    pub category:u32,
    pub related:Vec<u32>,
    pub agent_created:bool,
    pub used:bool,
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum GraphError{Bounds,DuplicateNode}
impl std::fmt::Display for GraphError{
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{
        f.write_str(match self{Self::Bounds=>"Graph metadata exceeds limits",Self::DuplicateNode=>"Duplicate graph node identity"})
    }
}
impl std::error::Error for GraphError{}

#[derive(Clone,Debug,PartialEq)]
pub struct DensityStats{
    pub nodes:usize,
    pub related_edges:usize,
    pub edges_per_node:f64,
    pub linked_nodes:usize,
    pub isolated_pct:f64,
    pub categories:usize,
    pub agent_created:usize,
    pub used:usize,
    /// Category identifiers/counts, descending count; ties retain input order.
    pub top_categories:Vec<(u32,usize)>,
}
#[derive(Clone,Debug,PartialEq)]
pub struct LearningGraph{
    /// Undirected pairs, smaller opaque ID first, first-seen order.
    pub edges:Vec<(u32,u32)>,
    pub density:DensityStats,
}

/// Round the actual nonnegative binary64 value to a decimal scale with a
/// ties-to-even rule (matching the pinned Python round for these bounded
/// inputs). Scaling in binary floating point first could erase which side of
/// the half-decimal the original float was on, e.g. 1/80 at 3 decimals.
fn decimal_round(value:f64,scale:u64)->f64{
    if value==0.0{return 0.0;}
    let bits=value.to_bits();
    let exponent=((bits>>52)&0x7ff) as i32-1023-52;
    let significand=(bits&((1u64<<52)-1))|(1u64<<52);
    let scaled=u128::from(significand)*u128::from(scale);
    let rounded=if exponent>=0{
        scaled<<exponent as u32
    }else{
        let shift=(-exponent) as u32;
        if shift>=128{0}else{
            let denom=1u128<<shift;
            let quotient=scaled/denom;
            let remainder=scaled%denom;
            let half=denom/2;
            quotient+u128::from(remainder>half || (remainder==half && quotient%2==1))
        }
    };
    rounded as f64/scale as f64
}

/// Build a bounded deterministic graph. Dangling/self references are ignored;
/// duplicate node identities are invalid, rather than silently overwritten.
pub fn summarize(nodes:&[GraphNode])->Result<LearningGraph,GraphError>{
    if nodes.len()>MAX_GRAPH_NODES{return Err(GraphError::Bounds);}
    let mut known=HashSet::with_capacity(nodes.len());
    let mut total=0;
    for node in nodes{
        if node.related.len()>MAX_NODE_RELATIONS{return Err(GraphError::Bounds);}
        total+=node.related.len();
        if total>MAX_GRAPH_RELATIONS{return Err(GraphError::Bounds);}
        if !known.insert(node.id){return Err(GraphError::DuplicateNode);}
    }
    let mut seen=HashSet::new();
    let mut edges=Vec::new();
    let mut linked=HashSet::new();
    let mut categories:Vec<(u32,usize)>=vec![];
    let mut positions=HashMap::<u32,usize>::new();
    for node in nodes{
        let pos=*positions.entry(node.category).or_insert_with(||{
            categories.push((node.category,0));categories.len()-1
        });
        categories[pos].1+=1;
        for &target in &node.related{
            if target==node.id || !known.contains(&target){continue;}
            let pair=(node.id.min(target),node.id.max(target));
            if seen.insert(pair){
                edges.push(pair);linked.insert(pair.0);linked.insert(pair.1);
            }
        }
    }
    let n=nodes.len().max(1);
    let category_count=categories.len();
    categories.sort_by(|a,b|b.1.cmp(&a.1)); // stable: preserve first occurrence on a tie
    categories.truncate(8);
    let density=DensityStats{
        nodes:nodes.len(),related_edges:edges.len(),
        edges_per_node:decimal_round(edges.len() as f64/n as f64,1000),
        linked_nodes:linked.len(),
        // Pinned reference uses denominator max(1,n), hence empty=100%.
        isolated_pct:decimal_round(100.0*(n-linked.len()) as f64/n as f64,10),
        categories:category_count,
        agent_created:nodes.iter().filter(|node|node.agent_created).count(),
        used:nodes.iter().filter(|node|node.used).count(),
        top_categories:categories,
    };
    Ok(LearningGraph{edges,density})
}

#[cfg(test)]
mod tests{
    use super::*;
    use serde_json::Value;
    fn node(id:u32,category:u32,related:Vec<u32>)->GraphNode{
        GraphNode{id,category,related,agent_created:false,used:false}
    }
    #[test]
    fn graph_pinned_original_fixtures(){
        let fixture:Value=serde_json::from_str(include_str!("../tests/fixtures/learning_graph_upstream.json")).unwrap();
        let rows=fixture["cases"].as_array().unwrap();
        assert!(rows.len()>=40);
        for row in rows{
            let input:Vec<_>=row["nodes"].as_array().unwrap().iter().map(|n|GraphNode{
                id:n["id"].as_u64().unwrap() as u32,
                category:n["category"].as_u64().unwrap() as u32,
                related:n["related"].as_array().unwrap().iter().map(|v|v.as_u64().unwrap() as u32).collect(),
                agent_created:n["agent_created"].as_bool().unwrap(),
                used:n["used"].as_bool().unwrap(),
            }).collect();
            let graph=summarize(&input).unwrap();
            let expected=&row["density"];
            assert_eq!(serde_json::json!(graph.edges),row["edges"],"{}",row["id"]);
            let d=&graph.density;
            for (key,actual) in [("nodes",d.nodes),("related_edges",d.related_edges),("linked_nodes",d.linked_nodes),
                ("categories",d.categories),("agent_created",d.agent_created),("used",d.used)]{
                assert_eq!(actual as u64,expected[key].as_u64().unwrap(),"{} {key}",row["id"]);
            }
            assert_eq!(d.edges_per_node,expected["edges_per_node"].as_f64().unwrap(),"{}",row["id"]);
            assert_eq!(d.isolated_pct,expected["isolated_pct"].as_f64().unwrap(),"{}",row["id"]);
            assert_eq!(serde_json::json!(d.top_categories),expected["top_categories"],"{}",row["id"]);
        }
    }
    #[test]
    fn graph_rejects_duplicate_and_bounds(){
        assert_eq!(summarize(&[node(1,1,vec![]),node(1,2,vec![])]),Err(GraphError::DuplicateNode));
        assert_eq!(summarize(&[node(1,1,vec![1;MAX_NODE_RELATIONS+1])]),Err(GraphError::Bounds));
        let too_many:Vec<_>=(0..MAX_GRAPH_NODES+1).map(|i|node(i as u32,0,vec![])).collect();
        assert_eq!(summarize(&too_many),Err(GraphError::Bounds));
        let too_many:Vec<_>=(0..65).map(|i|node(i,0,vec![0;64])).collect();
        assert_eq!(summarize(&too_many),Err(GraphError::Bounds));
    }
}

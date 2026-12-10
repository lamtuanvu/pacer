//! `pacer-routing` keeps a private copy of `tier_rank` and `target_tier` (it shares a layer with
//! `pacer-dispatch`, so it cannot depend on it). This pins the two together: the planner tier
//! fallback must pick the same tier as `pacer_dispatch::target_tier` for every combination.
use pacer_dispatch::target_tier;
use pacer_routing::route::fallback_tier;
use serde_json::{Value, json};

#[test]
fn routing_and_dispatch_pick_the_same_target_tier() {
    let tiers = ["small", "medium", "frontier", "unknown", "bogus"];
    let difficulties = [
        None,
        Some("simple"),
        Some("standard"),
        Some("complex"),
        Some("nope"),
    ];
    let mins: Vec<Option<&str>> = std::iter::once(None)
        .chain(tiers.iter().copied().map(Some))
        .collect();
    let mut checked = 0;
    for simple in tiers {
        for standard in tiers {
            for complex in tiers {
                let targets = json!({"simple": simple, "standard": standard, "complex": complex});
                for partial in [targets.clone(), json!({"standard": standard}), Value::Null] {
                    for difficulty in difficulties {
                        for min in &mins {
                            let routing = fallback_tier(difficulty, &partial, *min);
                            let guarded = difficulty == Some("complex") || min.is_some();
                            let dispatch = guarded
                                .then(|| {
                                    target_tier(difficulty.unwrap_or("standard"), &partial, *min)
                                })
                                .flatten();
                            assert_eq!(
                                routing, dispatch,
                                "difficulty {difficulty:?}, min {min:?}, targets {partial}"
                            );
                            checked += 1;
                        }
                    }
                }
            }
        }
    }
    assert!(checked > 1000);
}

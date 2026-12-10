//! R509: a vendor's doors are a FAMILY, and the family's order is how a door that cannot pay is
//! replaced. `glm` is the pay-as-you-go key and `glm-coding` the coding plan, and they bill apart -
//! so a balance that is empty on one says nothing about the other, and the only way to name the
//! other without a catalogue lookup per caller is the family the doors' names already spell.

use letibot_provider::presets::{ALL, GLM, GLM_ANTHROPIC, GLM_CODING, GLM_CODING_CN, Preset};

fn names(doors: &[&Preset]) -> Vec<&'static str> {
    doors.iter().map(|p| p.name).collect()
}

/// The word before the first dash, which is the word an operator says when they mean the vendor:
/// "start review children on glm".
#[test]
fn a_door_belongs_to_the_family_its_name_starts_with() {
    assert_eq!(GLM.family(), "glm");
    assert_eq!(GLM_CODING.family(), "glm");
    assert_eq!(GLM_CODING_CN.family(), "glm");
    assert_eq!(GLM_ANTHROPIC.family(), "glm");
    // The vendors that sell one door are their own family, and their own family is all they have.
    for one in ["grok", "openai", "gemini", "anthropic"] {
        let p = Preset::parse(one).expect("a door this build has");
        assert_eq!(p.family(), one);
        assert_eq!(names(&p.family_doors()), vec![p.name]);
    }
}

/// Every door of the vendor, in `ALL`'s order - which is the order a shared catalogue's row is
/// reached in, and the order a caller walks: `glm-coding` is the coding plan and comes before the
/// mainland one, so `glm` that cannot pay is answered by `glm-coding` first.
#[test]
fn the_glm_doors_are_one_family_in_all_order() {
    assert_eq!(
        names(&GLM.family_doors()),
        ["glm", "glm-coding", "glm-coding-cn", "glm-anthropic"]
    );
    // Asked from any of them: the family is a property of the family, not of the door it is asked
    // of - a caller holding `glm-anthropic` must reach the same list.
    for door in [GLM_CODING, GLM_CODING_CN, GLM_ANTHROPIC] {
        assert_eq!(names(&door.family_doors()), names(&GLM.family_doors()));
    }
    // Kimi's three are one family for the same reason, and its key is one account for two of them.
    let kimi = Preset::parse("kimi-code").expect("a door this build has");
    assert_eq!(kimi.family(), "kimi");
    assert_eq!(
        kimi.family_doors().len(),
        3,
        "{:?}",
        names(&kimi.family_doors())
    );
}

/// The list is every door the family has, itself included: what a caller wants is the OTHERS, and
/// a list that left `self` out would be a second rule about `self` that two callers could disagree
/// about. Every preset in `ALL` is in its own family's list.
#[test]
fn every_door_answers_its_own_family_with_itself_in_it() {
    for p in ALL {
        let doors = p.family_doors();
        assert!(
            doors.iter().any(|d| d.name == p.name),
            "`{}` is not in its own family: {:?}",
            p.name,
            names(&doors)
        );
        for d in &doors {
            assert_eq!(
                d.family(),
                p.family(),
                "`{}` is not one of `{}`s",
                d.name,
                p.name
            );
        }
    }
}

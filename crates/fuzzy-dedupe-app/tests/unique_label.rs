// SPDX-FileCopyrightText: 2026 L3Digital LLC
// SPDX-License-Identifier: GPL-3.0-only

//! The Unique cell and the Decision fallback keep a count that is not known
//! apart from a count of 0 (spec §11.4: "—" when there are none).
//!
//! A member row's count is unknown when its counterpart was chosen in
//! Compare with no direct edge and no current Original-mode comparison; no
//! scan-time row and no captured frame shows that state, so these tests
//! build the views by hand rather than through a scenario.

mod unique_label {
    use std::time::SystemTime;

    use fuzzy_dedupe_app::presentation::projections::{self, MemberView};
    use fuzzy_dedupe_app::presentation::state::QueueState;
    use fuzzy_dedupe_domain::{
        FileId, Measurement, Member, MemberRole, Permille, SnapshotId, Verification,
    };

    const REFERENCE: FileId = FileId::new(1);
    const TARGET: FileId = FileId::new(2);

    fn member() -> Member {
        Member {
            file: TARGET,
            name: "notes.md".to_owned(),
            folder: "docs".to_owned(),
            display_path: "docs/notes.md".to_owned(),
            size_bytes: 10,
            modified: SystemTime::UNIX_EPOCH,
            folder_protected: false,
            snapshot: SnapshotId::new(2),
            role: MemberRole::Reference,
        }
    }

    fn view(measurement: Option<Measurement>, unique: Option<u64>) -> MemberView {
        MemberView {
            reference: REFERENCE,
            counterpart: Some(REFERENCE),
            measurement,
            unique,
        }
    }

    fn similar() -> Measurement {
        Measurement::Similar(Permille::new(900).expect("in range"))
    }

    fn decision(view: &MemberView) -> &'static str {
        projections::decision_label(&member(), view, &QueueState::default())
    }

    #[test]
    fn unique_label_is_empty_for_an_unknown_count_and_dash_only_for_none() {
        // The edge-less Compare-chosen counterpart, and a measured one whose
        // count is not known: both must not read as "no unique lines".
        assert_eq!(projections::unique_label(&view(None, None)), "");
        assert_eq!(projections::unique_label(&view(Some(similar()), None)), "");

        assert_eq!(
            projections::unique_label(&view(Some(similar()), Some(0))),
            "—"
        );
        let reference_row = MemberView {
            reference: REFERENCE,
            counterpart: None,
            measurement: None,
            unique: None,
        };
        assert_eq!(projections::unique_label(&reference_row), "—");

        assert_eq!(
            projections::unique_label(&view(Some(similar()), Some(1))),
            "1 line"
        );
        assert_eq!(
            projections::unique_label(&view(None, Some(1204))),
            "1,204 lines"
        );
    }

    #[test]
    fn decision_fallback_treats_an_unknown_count_as_needing_review() {
        // Unknown: the engine's rule (not identical, count not known 0).
        assert_eq!(decision(&view(None, None)), "Review first");
        assert_eq!(decision(&view(Some(similar()), None)), "Review first");

        // Known zero and Same bytes stay Unreviewed whatever the count.
        assert_eq!(decision(&view(Some(similar()), Some(0))), "Unreviewed");
        let same_bytes = Some(Measurement::Identical(Verification::ByteVerified));
        assert_eq!(decision(&view(same_bytes, Some(0))), "Unreviewed");
        assert_eq!(decision(&view(same_bytes, None)), "Unreviewed");
        assert_eq!(decision(&view(same_bytes, Some(3))), "Unreviewed");

        // A measured row with a known count reads as it always has.
        assert_eq!(decision(&view(Some(similar()), Some(3))), "Review first");
    }
}

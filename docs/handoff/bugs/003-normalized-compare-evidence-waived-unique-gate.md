# 003: Normalized-view Compare evidence waived the unique-text gate

## Cause

`ReviewedPair.mode` was carried but never read in `crates/fuzzy-dedupe-engine/src/review/policy.rs`. A count of 0 measured after normalization satisfied the gate "Unique > 0" for a pair with no direct edge. Spec §10.1 defines Unique by original text. A test pinned the wrong behaviour.

## Fix

PR #68 accepts only Original-mode evidence. It decides a stored count's currency in one place (`ReviewState::link`), so the published value and the gate cannot disagree. An unknown count is published as `None`.

## Lesson

A field that is stored but never read is a finding in itself. When a gate reads a measurement, test it with a measurement that differs between views, not one that happens to agree.

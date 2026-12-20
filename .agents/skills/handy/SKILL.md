---
name: handy
description: Inspect and operate an already running Handy desktop through local automation.
---

Read `docs/agent-guide.md` for setup, examples, retry behavior and limits. Use the existing Handy desktop and its authenticated local automation endpoint. Discover IDs before mutations, retain request IDs for uncertain delivery, and release only intended activations.

Before creating a definition or starting anything, inspect the existing project and recipe catalog, then inspect candidate definitions and the selected lab's services and activations. Follow pagination and use exact IDs. Compare the requested purpose, dependencies, bindings, version and readiness with what the sanitized views actually show. A name match alone is not compatibility. Use a scoped dry run to review the graph and proposed acquisitions. Prefer a compatible existing definition and instance when appropriate, but a start still creates a new activation and can have side effects. Check exact instance ownership and leave other owners' claims intact. If a required fact is missing, redacted, stale or unknown, ask the owner or use an approved inspection path; do not infer it or duplicate resources to work around uncertainty. See [inspect before creating or starting](../../../docs/agent-guide.md#inspect-before-creating-or-starting).

For a targeted name search, use `handy services list --lab LAB_ID --name TEXT --fields name,ownership,reuseAction --json`. `reuseAction` is a discovery hint, not proof of compatibility or permission to mutate. Inspect the exact returned IDs and relevant lab claims before proceeding.

For portability, discover the exact recipe or project ID, review export omissions, and share only the returned bundle. In the recipient profile, stage through import preview and retain its session, revision, preview ID and request UUID for apply or an uncertain retry. Use explicit compatible reuse when requested. The recipient configures local bindings and reviews execution in the desktop before an explicit start.

For image changes, discover the exact lab, service and instance IDs. Review the selected candidate’s immutable identity, platform and provenance. Apply a fresh preview with its session and a new request UUID. Ask before approving a disclosed pull. On `INSTANCE_SHARED`, inspect the exact instance’s acquisitions and leave other owners’ claims untouched. Use a distinct restore preview and request UUID for the previous image. For an uncertain apply, look up its original request before retrying. Follow the [disposable image fixture walkthrough](../../../docs/agent-guide.md#select-and-restore-one-container-image).

For resource planning, inspect the selected lab's status and plan the exact target. Treat forecasts as estimates and surface shortages, unknowns and readiness blockers. Review policy changes before applying with both revisions and the original session, then keep the request UUID for an uncertain retry. Storage inspection is read-only. See the [resource budget walkthrough](../../../docs/agent-guide.md#inspect-and-review-resource-budgets).


For connected labs, inspect the selected service's connectivity in the existing image list and preview. Check approved alias and peers, observed attachment and the operation outcome. Expect peers to reconnect after a replacement. A portable export shares the saved baseline. Keep local connectivity approval in the recipient desktop and place needed fixture aliases and internal ports in the accompanying setup note.


Local container input requirements transfer as logical slots. Use the scoped image settings summary to identify the missing category. The recipient configures local inputs and approves the exact image in **Lab service settings** before starting or replacing it.

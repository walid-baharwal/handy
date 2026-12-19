# Portable recipe bundle v1

The [JSON schema](recipe-v1.schema.json) describes the document exchanged by Handy. The [nested fixture](fixtures/nested-recipe.json) shows a worker recipe that depends on an API and shares the project's logical binding requirements.

Bundle IDs belong to the document. Export follows nested recipes and service dependencies, includes the selected projects' intended members, and retains shared references. Handy validates the complete typed graph before staging. Bundles are limited to 256 KiB, 24 nested JSON levels, 1,024 records and 8,192 graph references.

A bundle contains names, relative working paths, declared dependency conditions, typed probe references and logical slots. An image recorded directly uses an approved published repository, immutable digest and platform. Local image IDs and registry locations with private address forms transfer as logical image requirements. Local commands, worktrees and remote endpoints use logical slots. Executable commands and arguments, absolute paths, credential references or values, live state, fixture data and execution approval remain with the source profile.

Import previews show new IDs, explicitly matched compatible definitions and missing bindings. Applying uses the reviewed mapping. Local approvals and resolving missing bindings are separate desktop actions. Start is a separate action.

## Supply local bindings

In the recipient profile, open the imported service's settings. Choose the project folder and set the executable with its arguments. Use the existing worktree, container and readiness settings when the recipe requires them. Link a configured worktree, approved endpoint or declared port to its matching requirement in the service's portable bindings. For a lab-specific worktree and data folder, configure the service in that lab. Review the local executable before an explicit start. Export and import never configure or acquire these local resources.

A one-shot container job can satisfy a completed dependency after it exits successfully. Readiness checks that run a local program apply to process services. Container services use a declared TCP or approved HTTP check when readiness is needed.


### Compose services

A typed Compose service carries a Docker engine slot and a separate Compose source slot. It can also carry an approved public image pin with repository, digest and platform. The recipient selects their own approved worktree, Compose JSON file and service in the desktop. When the bundle carries a pin, the recipient's selected Compose service must use that exact image. Private registry locations and local image IDs become local source requirements. The source worktree ID, file name, service name, generated project identity, file contents and approvals stay in the original profile. Set up and review the recipient's source before starting. A Handy version with Compose portability support is required to import this launch kind.

# Portable recipe bundle v1

The [JSON schema](recipe-v1.schema.json) describes the document exchanged by Handy. The [nested fixture](fixtures/nested-recipe.json) shows a worker recipe that depends on an API and shares the project's logical binding requirements.

Bundle IDs belong to the document. Export follows nested recipes and service dependencies, includes the selected projects' intended members, and retains shared references. Handy validates the complete typed graph before staging. Bundles are limited to 256 KiB, 24 nested JSON levels, 1,024 records and 8,192 graph references.

A bundle contains names, relative working paths, declared dependency conditions, typed probe references and logical slots. An image recorded directly uses an approved published repository, immutable digest and platform. Local image IDs and registry locations with private address forms transfer as logical image requirements. Local commands, worktrees and remote endpoints use logical slots. Executable commands and arguments, absolute paths, credential references or values, live state, fixture data and execution approval remain with the source profile.

Import previews show new IDs, explicitly matched compatible definitions and missing bindings. Applying uses the reviewed mapping. Local approvals and resolving missing bindings are separate desktop actions. Start is a separate action.

## Supply local bindings

In the recipient profile, choose the intended **Run environment**, find the imported service in **Stacks** and open **Local requirements** on its row or under **More**. Choose the project folder and set the executable with its arguments. Use the existing worktree, container and readiness settings when the recipe requires them. Link a configured worktree, approved endpoint or declared port to its matching requirement in the service's portable bindings. For a lab-specific worktree and data folder, configure the service in that lab. Review the local executable before an explicit start. Export and import never configure or acquire these local resources.

A one-shot container job can satisfy a completed dependency after it exits successfully. Readiness checks that run a local program apply to process services. Container services use a declared TCP or approved HTTP check when readiness is needed.


### Compose services

A typed Compose service carries a Docker engine slot and a separate Compose source slot. It can also carry an approved public image pin with repository, digest and platform. The recipient selects their own approved worktree, Compose JSON file and service in the desktop. When the bundle carries a pin, the recipient's selected Compose service must use that exact image. Private registry locations and local image IDs become local source requirements. The source worktree ID, file name, service name, generated project identity, file contents and approvals stay in the original profile. Set up and review the recipient's source before starting. A Handy version with Compose portability support is required to import this launch kind.


## Share a reviewed main baseline

1. In a clean checkout of the reviewed main revision, record each participating repository's public name and full commit ID in a setup note. Use logical names for private repositories. Include exact public image repository, digest and platform when approved for sharing. Resolve private repository access and checkout instructions through your team's existing setup.
2. Save intentional definition changes in Handy before exporting. Run `handy recipes export --recipe RECIPE_ID --json` and review its omissions and required bindings. Share `data.bundle` and the setup note. The bundle reflects saved definitions and approved saved image pins. Temporary image switches, lab restores, observed versions, resource overrides and local network approvals stay in the source profile. Resolve any unconfirmed definition save before exporting.
3. In the setup note, give each required local peer alias and internal service port, for example `api:8080` and `db:5432` for a disposable fixture. These are instructions for the recipient's desktop setup. The recipient previews and applies the bundle, binds their local sources and opts in to connectivity for each participant in the selected lab. Clone repositories, install dependencies and acquire images under the recipient's existing approvals. Start is a separate action.


### Local container requirements

A saved container binding can contribute logical slots for loopback publication, persistent data, read-only files, public environment inputs, secret inputs and a local test endpoint. Repeated slots preserve the number of required inputs. Source lab IDs, assigned ports, addresses, filenames, container paths, volume references, environment names or values, and private reference names stay local.

In the recipient lab, open **Versions** and review **Lab service settings** for the selected service. Choose the matching local inputs and approve the exact image that will receive them. Approval in another lab leaves these requirements unresolved. A version restore selects an image and keeps the local data. Review data-format compatibility and recovery separately.

# Verification for this source snapshot

The x86-64 build uses the same program source as this snapshot. Package
identity, file checksums, startup, and compatibility with glibc 2.36 or newer
were checked. Eight isolated runtime checks passed using local model stubs:

- TaskDriven model picker and activation, phase-based switching, and fallback
  when the configured model is absent from the catalog.
- Model metadata on MCP calls and a Guardian denial that prevented the
  requested test command after a model switch.
- The interruption notice and resume of an existing conversation, plus
  rejection of project-level YOLO and transcript overrides.
- Opening a side chat and returning to the main conversation with its display
  history and plain transcript intact.

Three isolated tests also covered the disk-backed display-text cache and its
write-failure fallback. Two local sessions were resumed with the built
package and their existing histories were checked. These checks cover selected
paths, and the full test suite was not run. No ARM package was built for this
snapshot. This branch distributes source code. See [license compliance](license-compliance.md).

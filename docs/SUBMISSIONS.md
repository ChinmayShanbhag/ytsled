# Distribution and directory submissions

## yt-dlp wiki entry

Proposed entry for a Related Projects section. The wiki currently routes contributions through the [yt-dlp-wiki repository](https://github.com/yt-dlp/yt-dlp-wiki).

```markdown
- [ytsled](https://github.com/ChinmayShanbhag/ytsled) - A Rust companion to yt-dlp that cleans and indexes subtitles in SQLite and exports searchable transcripts and LLM context packs.
```

## MCP directories

- The [official MCP Registry](https://registry.modelcontextprotocol.io/) accepts `server.json` from the tag workflow once the matching crate is public. The [reference servers repository](https://github.com/modelcontextprotocol/servers/blob/main/CONTRIBUTING.md) limits pull requests to maintainers.
- The MCP namespace uses the exact GitHub owner casing. To publish a release through its GitHub assets instead of its crate, dispatch the MCP Registry workflow with `bundles` enabled. The job packages the existing archives as MCP bundles and publishes a manifest with their SHA-256 checksums.
- [Awesome MCP Servers](https://github.com/punkpeye/awesome-mcp-servers/blob/main/CONTRIBUTING.md) requires a backlink from this repository to its [Glama listing](https://glama.ai/mcp/servers) before submission.
- `smithery.yaml` describes the local stdio command in Smithery’s legacy format. [Smithery retired its publishing CLI and managed hosting](https://www.smithery.ai/future).

## Release account settings

The first PyPI release requires a [pending Trusted Publisher](https://docs.pypi.org/trusted-publishers/creating-a-project-through-oidc/).

| Field | Value |
| --- | --- |
| PyPI project name | `ytsled` |
| GitHub owner | `ChinmayShanbhag` |
| Repository | `ytsled` |
| Workflow filename | `release.yml` |
| Environment | `pypi` |

After adding the publisher, rerun the failed PyPI publish job for the existing release tag.

GitHub Container Registry creates a new image package with private visibility. Set the package to public once to allow anonymous pulls. [GitHub Packages visibility settings](https://docs.github.com/en/packages/learn-github-packages/configuring-a-packages-access-control-and-visibility#configuring-visibility-of-packages-for-your-personal-account)

Set the `TAP_GITHUB_TOKEN` Actions secret to a GitHub token with Contents read and write access to both tap repositories to update them automatically. Each GitHub Release also includes the generated formula and Scoop manifest.

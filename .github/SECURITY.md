# Security

CodeBapu runs on your machine. It reads your workspace, and in Agent mode it edits files and runs commands after you approve them. Bugs in that boundary matter. Examples:

- a command that runs without approval when it should ask
- an edit outside the workspace
- data sent to an endpoint that is not on your machine without `codebapu.allowRemote`

## Reporting

Please report vulnerabilities privately through GitHub's [private vulnerability reporting](https://github.com/joravar/codebapu/security/advisories/new). Don't open a public issue. You should get a reply within 7 days.

## Supported versions

Only the latest release on the VS Code Marketplace and Open VSX gets fixes.

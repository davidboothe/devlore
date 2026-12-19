# Release snapshots

`devlore config diff --since <version>` compares the bundled defaults and
presets of an earlier release with this binary's. Each earlier 0.x release
it can name has a snapshot here, embedded in the binary with the rest of
`content/`:

```
content/releases/<version>/defaults.yaml        # crates/devlore-core/src/config/defaults.yaml at that tag
content/releases/<version>/presets/<name>.yaml  # content/presets/*.yaml at that tag
```

Only defaults and presets are kept (skills and roles aren't config). There
were no releases before this directory existed, so it holds no snapshot yet.

**At release time** (before tagging `v<version>`), copy the release's own
defaults and presets here, so the *next* binary can diff against it:

```sh
v=0.1.0
mkdir -p content/releases/$v/presets
cp crates/devlore-core/src/config/defaults.yaml content/releases/$v/
cp content/presets/*.yaml content/releases/$v/presets/
```

# Scram 0.1.2 for Linux x86_64

Tested on Debian 12.15 with glibc 2.36. Use a terminal with the standard GNU checksum, tar, gzip and install utilities. In the directory containing the archive and matching checksum, verify before extracting and installing.

```sh
sha256sum -c scram-0.1.2-linux-x86_64.tar.gz.sha256 &&
  tar -xzf scram-0.1.2-linux-x86_64.tar.gz &&
  install -Dm755 scram-0.1.2-linux-x86_64/scram "$HOME/.local/bin/scram" &&
  export PATH="$HOME/.local/bin:$PATH" &&
  scram --version &&
  scram --mock --tui
```

Press `q` to quit. To run directly after extraction, use `./scram-0.1.2-linux-x86_64/scram --mock --tui`. Add `export PATH="$HOME/.local/bin:$PATH"` to your shell profile to keep the command available in new terminals.

## Save and review a demo

Run in a fresh writable directory.

```sh
scram --mock --headless --db demo.db --session demo
scram inspect --db demo.db --session demo
scram report --db demo.db --session demo
scram report --db demo.db --session demo --format json
```

## Proxy

From the extracted directory, copy the example to a new file and edit its two base URLs for your upstreams. The defaults point to loopback fixtures.

```sh
cp -n routes.toml my-routes.toml
# Edit my-routes.toml before starting the server.
scram serve --headless --routes my-routes.toml --db proxy.db
```

The proxy listens on 127.0.0.1:8080 by default. Stop with Ctrl-C. The mock and basic proxy require no model files. [Optional local semantic model setup](https://github.com/Vansh0Sharma/scram/blob/v0.1.2/SEMANTIC.md)

## Update or remove

Quit Scram and repeat the verified installation with the new version in a fresh directory. Remove the executable with `rm "$HOME/.local/bin/scram"`. Your configuration and SQLite files remain separate. Your user owns databases created at the supplied paths, relative to the working directory unless absolute. Keep these private because recent tool arguments may be stored.

# Scram for Linux x86_64

Use the GNU/Linux x86_64 build on Debian 12 with glibc 2.36. In the directory containing both release files, run the following in a terminal.

```sh
sha256sum -c scram-0.1.2-linux-x86_64.tar.gz.sha256 &&
  tar -xzf scram-0.1.2-linux-x86_64.tar.gz &&
  install -Dm755 scram-0.1.2-linux-x86_64/scram "$HOME/.local/bin/scram" &&
  export PATH="$HOME/.local/bin:$PATH" &&
  scram --version &&
  scram --mock --tui
```

Press `q` to quit. Add the PATH line without its trailing `&&` to your shell profile for future terminals. The mock needs no provider credentials or model files.

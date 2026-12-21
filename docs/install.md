# Install

You need `oc` on your PATH and a login to your cluster (`oc login`). A plain Kubernetes cluster
works too, as long as `oc` can talk to it.

## With cargo (recommended)

cargo builds ocdeck from source on your machine. This also works on machines that block
downloaded programs without a signature. You need Rust (through [rustup](https://rustup.rs)).
On Windows you also need the
[Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with
"Desktop development with C++". You don't need Node.js.

```sh
cargo install --git https://github.com/JohnSoellnerDev/ocdeck --locked ocdeck
```

ocdeck ends up in `~/.cargo/bin` (on Windows `%USERPROFILE%\.cargo\bin`). rustup has already put
this folder on your PATH. For a certain version, add a tag like `--tag v0.9.0`.

## Update

Quit the running ocdeck with `ocdeck quit`, then run the install command again. Windows can't
replace the file of a running program. On the other systems, `ocdeck up` and `ocdeck local`
would refuse to work with the old ocdeck anyway (see [After an update](cli.md#after-an-update)).

## Prebuilt binaries

Each [release](https://github.com/JohnSoellnerDev/ocdeck/releases) has one archive per system.

| System | File |
| --- | --- |
| Linux (x86_64) | `ocdeck-<version>-x86_64-unknown-linux-gnu.tar.gz` |
| Linux (ARM) | `ocdeck-<version>-aarch64-unknown-linux-gnu.tar.gz` |
| macOS with Apple chip | `ocdeck-<version>-aarch64-apple-darwin.tar.gz` |
| macOS with Intel chip | `ocdeck-<version>-x86_64-apple-darwin.tar.gz` |
| Windows | `ocdeck-<version>-x86_64-pc-windows-msvc.zip` |

The archive holds a single program. Put it in a folder on your PATH. On Linux and macOS:

```sh
tar -xzf ocdeck-*.tar.gz
mkdir -p ~/.local/bin && mv ocdeck ~/.local/bin/
```

Apple has not notarized the program. To let it start on macOS, remove the mark your browser set
when it downloaded the file. You only need to do this once.

```sh
xattr -d com.apple.quarantine ~/.local/bin/ocdeck
```

On Windows, put `ocdeck.exe` from the ZIP file in a folder on your PATH. The program isn't
signed, so Windows warns you on the first start. Click **More info**, then **Run anyway**. If
your machine doesn't allow that, install ocdeck with cargo. ocdeck needs Windows 10 version 1809
or newer and `oc.exe` on your PATH (or `--oc C:\path\to\oc.exe`).

The Linux binaries are built on Ubuntu 22.04 and run on current distributions. For old
systems like RHEL 8, build ocdeck yourself.

`SHA256SUMS.txt` next to the archives has their checksums, in case you want to check the files.
Releases also include a GitHub build provenance attestation:

```sh
gh attestation verify ocdeck-<version>-<target>.tar.gz --repo JohnSoellnerDev/ocdeck
```

## Build from source

You need Rust (through [rustup](https://rustup.rs)).

```sh
git clone https://github.com/JohnSoellnerDev/ocdeck.git
cd ocdeck
cargo build --release
./target/release/ocdeck
```

The built UI (`ui/dist`) is part of the repository, so you need Rust only and no Node.js. cargo
downloads the dependencies from crates.io the first time and whenever `Cargo.lock` changes.
After that, `cargo build --release --offline` builds without a network.

## Desktop window (experimental)

`app/` holds a wrapper that shows the same UI in its own window. It also lists your profiles in
the menu bar, where you can switch them on and off. It needs Rust 1.92 or newer.

```sh
cargo run --release -p ocdeck-app
```

The desktop window isn't part of the releases yet. Its code compiles for macOS, but it hasn't run
on a Mac yet. It opens downloads from pods in your default browser. The tested way is `ocdeck`
with the UI in your browser.

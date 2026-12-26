# リリースの手順

版を上げてタグを付け、Mac・Linux・Windowsで1回ずつコマンドを実行し、下書きを確かめて公開します。CIはないので、配布物は手元の3台で作ります。

## 用意するもの

| マシン             | 作る対象                      | このマシンに要るもの                                                                        |
| ------------------ | ----------------------------- | ------------------------------------------------------------------------------------------- |
| Apple SiliconのMac | `darwin-arm64`・`linux-arm64` | [開発環境](development.md#必要な環境)と、DockerまたはPodman                                 |
| x64のLinux         | `linux-x64`                   | [開発環境](development.md#必要な環境)のうちNode.jsとRust、DockerまたはPodman                |
| x64のWindows       | `win32-x64`                   | [開発環境](development.md#必要な環境)と、`PATH`から見つかる`python.exe`（テストが使います） |

どのマシンにも、`sabit63/memnive`に書き込める`gh auth login`（asset digestを返せる版）と、非公開の`memnive-core`および`psynive-core`を取得できるGitの認証が要ります。

Linux向けのビルドでは、`docker info` が成功すればDockerを使い、失敗した場合は `podman info` でPodmanを確認します。MacでPodmanを使う場合は、先に `podman machine start` で仮想マシンを起動してください。

Linux向けのビルドでは、ホストの `cargo fetch --locked` で依存を取得し、Git の認証をコンテナーに渡しません。コンテナー内でオフラインになるのは Cargo だけです。`rustup toolchain install` と `pnpm install --frozen-lockfile` にはネットワーク接続を用意してください。

## 1. 版を上げて、タグを付ける

ルートの`Cargo.toml`の`[workspace.package]`にある`version`を書き換えます。版を書く場所はここだけです。

```sh
cargo update --workspace
pnpm run ci
```

`Cargo.toml`と`Cargo.lock`をコミットして`main`にpushし、そのコミットに`v<version>`の注釈付きタグを付けます。

```sh
VERSION=<version>
git tag -a v$VERSION
git push origin v$VERSION
```

`git tag`で開くエディターに書いた文が、そのまま下書きのリリースノートになります（作成後にタグを直しても下書きには反映されません）。書き方は次のとおりです。

- 1行目に、この版を一言で書きます。続けて、使う人に見える変化を箇条書きにします。全体で10行以内に収めます。
- 内部の整理、テスト、PRやコミットの一覧は書きません。
- 更新したあとに使う人の操作が要るときは、それを最初に書きます。
- 旧版へ戻すときに操作が要る変更がある場合は、その旨も書きます。

## 2. 3台で作る

各マシンで `git status` と現在のブランチを確認します。`git pull` は作業中のブランチを更新するので、以下は更新してよい `main` で実行してください。作業ブランチを保つ場合は別のチェックアウトを使えます。

最初は 1 台で開始し、GitHub に対象タグの下書きができてから残りの 2 台を並行して実行します。3 台で同時に初回実行すると下書きの作成が競合することがあります。競合で止まったマシンは下書きを確認してからスクリプトを再実行してください。

```sh
git pull --ff-only
node scripts/release.mjs v<version>
```

スクリプトはタグの内容を `target/release-source` に取り出してビルドします。作業ツリーの未コミットの変更は配布物に入りません。ビルドとテストに通った対象から、下書きのリリースに上がります。途中で止まったら、同じコマンドをもう一度実行します。上げ終えた対象は作り直しません。

ビルド結果は`target/release-target`（Linux向けは`target/linux-release-target`）に残し、次のリリースで使い回します。変わっていない依存ライブラリはコンパイルし直しません。消しても構いませんが、次のビルドは最初からになります。

各マシンは、担当するアーカイブとOSに合ったインストーラー（Windowsは`install.ps1`、macOS・Linuxは`install.sh`）を下書きに上げ、その時点でそろっているファイルの`SHA256SUMS`を更新します。MacとLinuxでは、下書きから一時ホームへの導入も試します。

7個のファイルがそろった時点で、どのマシンでも、すべてのアーカイブがタグの指すコミットから作られたことを確かめて、公開のコマンドを表示します。足りないものが表示された場合は、残りの作業が終わってから、どのマシンで同じコマンドをもう一度実行しても構いません。

## 3. 確かめて公開する

下書きのリリースノートと、次の7個のファイルを確かめます。

- `memnive-<version>-<target>.tar.gz`（`darwin-arm64`・`linux-arm64`・`linux-x64`・`win32-x64`）
- `install.sh`・`install.ps1`
- `SHA256SUMS`

公開すると、`memnive update`と、版を指定しない導入の対象になります。

```sh
gh release edit v<version> --draft=false --latest
```

## やり直すとき

公開する前にコードを直すときは、下書きとタグを消し、直したコミットで手順1のタグ付けからやり直します。4つの対象は同じコミットから作る必要があるので、3台すべてで作り直します。

```sh
gh release delete v$VERSION --yes
git push --delete origin v$VERSION
git tag -d v$VERSION
```

公開した版のタグとファイルは変えません。不具合は、版を上げて直します。

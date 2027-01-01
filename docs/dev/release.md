# リリースの手順

リリースは 4 つのアーカイブ（`darwin-arm64`・`linux-arm64`・`linux-x64`・`win32-x64`）と `install.sh`・`install.ps1`・`SHA256SUMS` の計 7 ファイルを GitHub Releases の下書き（Draft）にそろえて検証してから手動で公開します。

ビルドは **CI/CD（GitHub Actions）** と **ローカル** の 2 つの方法があり、同じ下書きに対して組み合わせて実行できます（ローカル実行では、すでに下書きにある対象は自動でスキップされます）。

## 1. 版を上げてタグを付ける（共通）

ルートの `Cargo.toml` の `[workspace.package]` にある `version` を書き換えます。版を書く場所はここだけです。利用者向けの変更は [ユーザーガイド](../README.md) と該当する仕様に反映します。続けて[全体の検証](development.md#全体の検証)を通します。

```sh
cargo update --workspace
pnpm run ci
```

`Cargo.toml` と `Cargo.lock` をコミットして `main` に push し、そのコミットに注釈付きタグを付けて push します。以下は sh の例です。各ホストで `VERSION` に `Cargo.toml` の版を先頭の `v` なしで設定します。

```sh
printf 'リリースする版（v なし）> '
read -r VERSION
```

入力した版が正しいことを確認してからタグを作ります。

```sh
git tag -a "v${VERSION:?版が未設定です}"
git push origin "v${VERSION:?版が未設定です}"
```

`git tag` で開くエディターに書いた文が、そのまま下書きのリリースノートになります。1 行目に版の要点を書き、続けて利用者に見える変更を短く箇条書きにします。

## 2. CI/CD（GitHub Actions）での作成

タグを push したあと、`Build release draft` ワークフローを手動実行します。

```sh
gh workflow run release.yml -f "tag=v${VERSION:?版が未設定です}"
```

- 対象: `linux-x64`・`linux-arm64`・`win32-x64`（`ubuntu-24.04-arm` が使えない環境のみ `-f include_linux_arm64=false` を指定します）。
- 構成: 各ビルドジョブ（`build-linux-x64`・`build-linux-arm64`・`build-win32-x64`）は `contents: read` 権限のみでタグを checkout し、Cargo キャッシュを使わずに並列ビルドして artifact へ保存します。完了後、`contents: write` を持つ `publish-draft` ジョブだけが artifact を取得し、タグのコミットに対する各アーカイブの manifest を検証したうえで下書きへアップロードします。続けて `SHA256SUMS` を一度だけ同期し、Linux で一時ディレクトリへの試験導入を行います。
- Actions に含まれない対象（`darwin-arm64`、および `include_linux_arm64=false` 時の `linux-arm64`）は、対応するホストで次の「ローカルでの作成」を実行して同じ下書きへ追加します。

## 3. ローカルでの作成

各ホストでタグのコミットを checkout し、`gh`（書き込み権限・asset digest を返せる版）でログインした状態で次を実行します。

```sh
git fetch --tags origin
git checkout "v${VERSION:?版が未設定です}"
node scripts/release.mjs "v${VERSION:?版が未設定です}"
```

ホストごとの担当対象と必要環境は次のとおりです。

| ホスト            | 担当対象                      | 追加で必要な環境                                         |
| ----------------- | ----------------------------- | -------------------------------------------------------- |
| Apple Silicon Mac | `darwin-arm64`・`linux-arm64` | Linux 向けビルドを行う場合のみ Docker または Podman      |
| x64 Linux         | `linux-x64`                   | Docker または Podman                                     |
| arm64 Linux       | `linux-arm64`                 | Docker または Podman                                     |
| x64 Windows       | `win32-x64`                   | `PATH` から見つかる `python.exe`（リリーステストで使用） |

- Linux 向けのコンテナビルドでは `docker info` が成功すれば Docker、失敗した場合は `podman info` で Podman を使います。Mac で Podman を使う場合は先に `podman machine start` で仮想マシンを起動してください。
- 複数ホストから手動で初回実行する場合は、下書き作成の競合を防ぐため最初の 1 台で下書きが作られてから残りのホストを実行してください。途中で止まった場合も同じコマンドの再実行で再開できます。
- 7 ファイルすべてが下書きにそろった時点で、全アーカイブがタグの指すコミットから作られたことを検証し、公開コマンドを表示します。

## 4. 公開とやり直し

下書きのリリースノートと 7 ファイルがそろっていることを確認してから、手動で公開します（ワークフローは自動公開しません）。

```sh
gh release edit "v${VERSION:?版が未設定です}" --draft=false --latest
```

公開済みの版（タグとファイル）は不変として扱い、修正は新しい版で行います。公開前に作り直す場合は、`VERSION` が削除対象の下書きの版であることを再確認し、下書きとタグを削除してから正しいコミットに付け直します。

```sh
gh release delete "v${VERSION:?版が未設定です}" --yes
git push origin --delete "v${VERSION:?版が未設定です}"
git tag -d "v${VERSION:?版が未設定です}"
```

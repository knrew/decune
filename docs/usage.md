# decune の使い方

この文書は、`decune` のインストールと日常操作をまとめた利用者向けの基本ガイドです。設定の使い方は [configuration.md](configuration.md)、ポートの利用は [ports.md](ports.md)、複数クローンの同時利用は [clone-isolation.md](clone-isolation.md)、正確な公開挙動、設定スキーマ、セキュリティ境界は [specification.md](specification.md) を参照してください。

## インストール

アップグレードする場合は、対象ワークスペースで動いている attached `decune up` session をすべて終了してください。更新後に新しいバージョンで `decune up` を起動し直します。新旧の decune host daemon とコンテナ側クライアントが混在する構成の互換性は保証されません。

### 最新安定版をインストールする

次のコマンドは GitHub Releases から `install.sh` を取得し、ダウンロードに成功したら実行します。スクリプトはホストに合うアーカイブを同じリリースから取得し、`SHA256SUMS` で検証してから `decune` を配置します。

```sh
sh -c 's=$(curl --proto "=https" --tlsv1.2 -fsSL https://github.com/knrew/decune/releases/latest/download/install.sh) && sh -c "$s"'
```

既定のインストール先は `$HOME/.local/bin` です。別の場所にインストールするには、実行前に `DECUNE_INSTALL_DIR` を設定してエクスポートしてください。スクリプトはインストール先を必要に応じて作成します。シェルの設定は変更しません。インストール先が `PATH` に含まれていない場合は追加してください。

### バージョンを固定する

CI などでバージョンを固定する場合は、URL の `latest/download` を `download/vX.Y.Z` に置き換えます。`vX.Y.Z` には [GitHub Releases](https://github.com/knrew/decune/releases) で `install.sh` を添付しているリリースのタグを指定してください。

スクリプト自体の出所も確認するには、次のように保存し、GitHub CLI でビルド証明を検証してから実行します。`--dir` で指定したインストール先は `DECUNE_INSTALL_DIR` より優先されます。

```sh
(
  set -eu
  tag=vX.Y.Z
  script="$(mktemp)"
  trap 'rm -f "$script"' EXIT
  curl --proto '=https' --tlsv1.2 -fsSL "https://github.com/knrew/decune/releases/download/$tag/install.sh" -o "$script"
  gh attestation verify "$script" -R knrew/decune
  sh "$script" --dir "$HOME/.local/bin"
)
```

### 手動アーカイブインストール

`vX.Y.Z` をリリースのタグに置き換え、ホストに合う target triple を選んでください。

```sh
(
  set -eu
  tag=vX.Y.Z
  target=x86_64-unknown-linux-musl
  archive="decune-${tag}-${target}.tar.gz"
  base="https://github.com/knrew/decune/releases/download/$tag"

  curl --proto '=https' --tlsv1.2 -fsSLO "$base/$archive"
  curl --proto '=https' --tlsv1.2 -fsSLO "$base/SHA256SUMS"
  awk -v file="$archive" '$2 == file' SHA256SUMS > SHA256SUMS.selected
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -c SHA256SUMS.selected
  else
    shasum -a 256 -c SHA256SUMS.selected
  fi

  tar -xzf "$archive"
  sudo install -m 0755 "decune-${tag}-${target}/decune" /usr/local/bin/decune

  /usr/local/bin/decune --version
)
```

対応する target:

- `x86_64-unknown-linux-musl`
- `aarch64-unknown-linux-musl`
- `x86_64-apple-darwin`
- `aarch64-apple-darwin`

ソースコードからのインストールには、`Cargo.toml` の `rust-version` 以上の Rust stable が必要です。手順は [development.md](development.md#ソースからのローカルインストール) を参照してください。

## 要件

- Linux または macOS ホスト
- Docker CLI `docker`
- Docker Compose v2 プラグイン
- Docker デーモンへ接続できる権限
- Git credential forwarding を使う場合: ホスト側の `git`
- GitHub CLI token forwarding を使う場合: ホスト側の `gh`

必要な Docker Compose の機能は [specification.md](specification.md#21-ホスト要件) を参照してください。

## クイックスタート

### image-based

対象リポジトリに Dev Container configuration を用意します。

```jsonc
// .devcontainer/devcontainer.json
{
  "name": "example",
  "image": "mcr.microsoft.com/devcontainers/base:ubuntu",
  "remoteUser": "vscode",
  "features": {
    "ghcr.io/devcontainers/features/github-cli:1": {}
  },
  "forwardPorts": [5173],
  "postCreateCommand": "echo ready"
}
```

起動してリモートユーザーのシェルに接続します。

```sh
decune up
```

### Dockerfile-based

Dockerfile から開発コンテナをビルドする場合は `build.dockerfile` を指定します。

```jsonc
// .devcontainer/devcontainer.json
{
  "name": "dockerfile-example",
  "build": {
    "dockerfile": "Dockerfile",
    "context": "..",
    "options": [
      "--platform=linux/amd64",
      "--ssh=default",
      "--secret",
      "id=npm,env=NPM_TOKEN",
      "--network",
      "host"
    ]
  },
  "remoteUser": "vscode"
}
```

`build.options` の値はプロセス引数に出ます。秘密情報の実値は書かず、`--secret id=npm,env=NPM_TOKEN` のように Docker BuildKit の secret 参照を使ってください。

`build.dockerfile` は解決後の `build.context` 配下にある必要があります。コンテキスト外の Dockerfile を使う場合は、Dockerfile をコンテキスト内に移動するか、`build.context` を Dockerfile を含むディレクトリへ広げてください。

### Docker Compose-based

Docker Compose を使う場合は `dockerComposeFile` と `service` を指定します。

```jsonc
// .devcontainer/devcontainer.json
{
  "name": "compose-example",
  "dockerComposeFile": "compose.yaml",
  "service": "app",
  "runServices": ["app", "db"],
  "workspaceFolder": "/workspaces/example",
  "features": {
    "ghcr.io/devcontainers/features/github-cli:1": {}
  },
  "forwardPorts": ["app:5173", "db:5432"],
  "postCreateCommand": "echo ready"
}
```

```yaml
# .devcontainer/compose.yaml
services:
  app:
    image: mcr.microsoft.com/devcontainers/base:ubuntu
    volumes:
      - ..:/workspaces/example:cached
    command: sleep infinity
  db:
    image: postgres:16
    environment:
      POSTGRES_PASSWORD: postgres
```

Docker Compose-based configuration では Compose サービスの実行時設定を Docker Compose に委譲します。ワークスペースの bind mount は `service` で指定したサービスの `volumes` に、Docker published port は Compose サービスの `ports` に書いてください(ポートの使い分けは [ports.md](ports.md))。

## コマンド

```text
decune <COMMAND> [OPTIONS] [WORKSPACE]
```

対象を指定しない場合はカレントディレクトリを使います。`decune status` は引数なしで一覧を表示します。Git リポジトリ内ではリポジトリルートを workspace root として扱います。`decune exec` だけは、コンテナ内で実行するコマンドを `--` の後ろに置きます(`decune exec [WORKSPACE] -- <COMMAND>...`)。各コマンドの正確な契約と全オプションは [specification.md 3 章](specification.md#3-cli) を参照してください。

### `decune up`

開発コンテナを作成または起動し、リモートユーザーのシェルに接続します。既存のコンテナを再利用できる場合は、実行中ならそのまま接続し、停止中なら起動してから接続します。Docker が元のイメージ ID を見つけられない場合は、作成時のタグでローカルのイメージを探します。

```sh
decune up
```

よく使う操作:

- シェルに接続せず起動だけ行う: `decune up --detach`。port forwarding と、Git HTTPS の認証転送、`gh` の認証は維持されません。転送済みの SSH agent はコンテナの中から使えます(ポートへの影響は [ports.md](ports.md#--detach-とポート))。
- `devcontainer.json` を明示する: `decune up --config .devcontainer/other/devcontainer.json`
- global decune config を適用しない: `decune up --no-global-config`
- port forwarding を追加する: `decune up -p 8080:3000`(使い方は [ports.md](ports.md#manual-port-forwarding))

`session.shell`、`session.container_cli`、転送先ポートだけを変えたら、次の通常の `up` で反映されます。ただし、Dockerfile のビルドコンテキストに `.decune/config.toml` が含まれると、シェルだけの編集でもビルド入力が変わります。ビルドで使わない場合は `.dockerignore` で除外してください。

ホスト連携の許可を変更した場合、許可の記録がない場合、認証用のマウントが異なる場合は、`rebuild` が必要です。

環境変数など作成時の設定を変更しても、前回の記録と一致する実行中のコンテナには、警告を出して元の設定で接続できます。image モードでは、作成時のイメージ ID とタグが両方とも見つからなくても、ローカルのベースイメージから設定変更を判定できれば接続できます。この接続では新たに認証情報やポートを転送せず、シェルを終了してもコンテナは停止しません。

たとえば、image/Dockerfile モードで新しい Feature が作るユーザーを `remoteUser` や `containerUser` に指定しても、再利用時は前回のユーザーで接続します。設定から削除したマウントや環境変数も、実行中のコンテナでは引き続き使えます。変更を反映するときや、設定を変えた後に停止中のコンテナを起動するときは `decune rebuild` を使ってください。

Compose の `service` を切り替えたり改名したりしたとき、以前の primary container が残っていれば `decune up` はエラーで終了します。コンテナの書き込み層に残したいファイルがあれば、退避してから `decune rebuild` を実行してください。詳しい条件は [specification.md 3.2 節](specification.md#32-up) を参照してください。

### `decune rebuild`

開発コンテナまたは Compose プロジェクトを再作成します。設定変更を反映するときや、イメージを作り直したいときに使います。decune が管理するボリュームは保持されます。

```sh
decune rebuild
decune rebuild --no-cache          # ビルドキャッシュを使わずにビルドし直す
decune rebuild --pull              # ベースイメージ / Compose サービスのイメージを pull し直す
decune rebuild --update-features   # Feature lock よりレジストリ/タグの再解決を優先する
```

### `decune exec`

最後の `decune up` / `decune rebuild` のシェルと同じユーザー、環境変数、作業ディレクトリで、動いているコンテナの中でコマンドを一つ実行します。コマンドとその引数は `--` の後ろに置きます。

```sh
decune exec -- npm test                    # 現在のワークスペースで実行する
decune exec path/to/workspace -- ls -la    # ワークスペースを指定する
echo input | decune exec -- cat            # stdin はコマンドにつながる
decune exec -- make lint | tee lint.log    # decune の警告とエラーは stderr に出る
```

- `up --detach` の後や、別の端末で attached `decune up` session を開いている間に使えます。コマンドの exit code がそのまま `decune exec` の exit code になります。
- `exec` は `devcontainer.json` と decune config を読み直しません。直近の `up` が設定変更を警告して続行した場合は、`exec` も警告を出して元の設定で実行します。
- コンテナが停止している、または `up` をまだ実行していない場合は、`decune up` を促すエラーになります。コンテナを起動することはありません。
- stdin と stdout の両方が端末のときだけ TTY を割り当てます。パイプやファイルにつないだときは TTY を割り当てず、コマンドの stdout と stderr を分けて届けます。
- lifecycle command や decune hook は実行しません。port forwarding と decune host daemon も起動しません。
- Git HTTPS の認証には attached `decune up` が必要です。転送済みの SSH agent は使えます。
- `exec` は同じコンテナで利用中の GitHub CLI の認証を共有します。先に `up` のシェルを閉じると、最後の利用者が離れるまでコンテナの停止を保留します。認証情報を消去してから `up` の `shutdownAction` に従って停止します。最後の `exec` が強制終了した場合、次の `exec` は保留した停止処理を完了し、コマンドを実行せずに終了します。再開には `decune up` を使ってください。
- 実行の文脈と挙動の契約は [specification.md 3.10 節](specification.md#310-exec) を参照してください。

### `decune down`

decune が管理するコンテナまたは Compose プロジェクトを停止します。ボリューム、状態、イメージは保持され、次の `decune up` で再利用できます。

```sh
decune down
```

### `decune status`

decune が管理するワークスペース環境の状態を read-only で表示します。

```sh
decune status                    # 全ワークスペースの summary
decune status path/to/workspace  # 指定ワークスペースの detail
```

一覧でワークスペースごとの実行状態、設定状態、ヘルス、ポート数、問題の数を確認できます。管理対象の Docker ボリュームだけが残っている場合も、`ID` と、ラベルから分かれば `WORKSPACE` にパスが表示されます。

詳細の `Action` で必要な操作を確認できます。ホストとコンテナ内の `Resources` には、管理対象の Docker ボリュームの名前と出どころが表示されます。

```text
  Volumes: 2
  Volume: app_data (compose)
  Volume: build-cache (mounts)
```

`compose` は Compose プロジェクト、`mounts` はワークスペースの管理ラベルから特定したボリュームです。`clean` が扱う XDG 配下の decune-managed data は件数に含まれません。表示の条件は [仕様 3.5 節](specification.md#35-status)、`remove` で削除する範囲は [仕様 3.7 節](specification.md#37-remove--rm) を参照してください。

### `decune ports`

decune が管理しているワークスペースについて、現在有効なホスト側ポートの利用状況を read-only で表示します。port forwarding と Docker published port の両方が同じ一覧に出ます。

```sh
decune ports          # 現在のワークスペース
decune ports --all    # ワークスペース横断
decune ports --json   # JSON 出力
```

表の見方と relocation の確認方法は [ports.md](ports.md#decune-ports-での確認)、列と JSON スキーマの契約は [specification.md 3.6 節](specification.md#36-ports) を参照してください。

### コンテナ内の `decune`

active な attached `decune up` session がある間、primary container の中から、現在のワークスペースに固定された read-only のクエリを実行できます。

```sh
decune status
decune ports
decune ports --json
```

- コンテナ内の `status` は、起動時に記録した状態とクエリ時点の decune-managed Docker リソースの比較を表示します。ホスト側のように現在の設定ファイルを読み直す確認は行わず、`Live workspace: not checked` と表示されます。ホストで行う操作が必要な場合は `Action (run on host)` に表示されます。
- コンテナ内ではワークスペースを指定できません。`up` / `rebuild` / `exec` / `down` / `remove` / `clean` などのホスト専用コマンドも実行できません。
- `up --detach` の完了後や attached `decune up` session の終了後は、artifact が残っていてもクエリは利用できません。
- `/usr/local/bin/decune` を準備できなかったという警告がホスト側に出た場合は、コンテナ内で `/run/decune/decune status` のようにパスを直接指定して実行してください。

有効/無効の設定は [configuration.md](configuration.md#session)、クエリの契約とセキュリティ境界は [specification.md 3.9 節](specification.md#39-コンテナ内の-decune-cli) を参照してください。

### `decune remove` / `decune rm`

削除する前に、そのワークスペースの `decune up` と、GitHub CLI の認証を共有している `exec` を終了してください。セッションが使用中のランタイムは削除できません。

指定したワークスペースで decune が管理するコンテナまたは Compose プロジェクト、ボリューム、状態・ランタイムファイルを削除します。利用者が管理するイメージやボリュームは残ります。

**名前付きボリュームを削除すると、ほかのワークスペースが書き込んだデータも消えます。** image/Dockerfile モードでは、最初に `up` でボリュームを作成したワークスペースが所有元です。共有先の `decune status` に `Volumes: 0` と表示されても、所有元の `remove` でボリュームが削除されることがあります。

`--all-workspaces` は対象のコンテナをすべて削除してからボリュームの使用状況を確認します。所有元と共有先を一括削除すると、対象外のコンテナが参照していない限り、削除候補の共有ボリュームも削除されます。

```sh
decune remove
decune remove --images          # decune が生成したイメージも削除する
decune remove --all-workspaces  # すべてのワークスペースを対象にする
```

`[y/N]` の前に、ワークスペースごとに削除候補の名前付きボリュームが表示されます。`--no-confirm` を指定すると、候補一覧とデータ削除の警告も省略されます。削除候補やコンテナが使っていた名前付きボリュームが残ると、`--no-confirm` でも `Keeping Docker volume` に続いて名前と理由が表示されます。

decune は管理ラベルで選んだボリュームの所有元を削除直前に再確認します。確認待ちの間に同じ名前で作り直したボリュームが、decune の管理対象外になった場合や別のワークスペースの所有になった場合は残ります。

#### データを残したい場合

残したいボリュームが候補にあれば、Enter キーを押してキャンセルしてください。リソースや認証用ファイルはそのまま残ります。所有元を削除する前に、必要なデータをボリュームの外に退避してください。これから共有する場合は、[最初の `up` より前にボリュームを作成](configuration.md#mounts)してください。

Compose の複数のキーが同じ Docker ボリュームを指し、一部だけに `external: true` があると、`remove` は削除前にエラーになります。ボリュームを残すには、エラーに表示された名前を指すすべてのキーに `external: true` を指定してから、もう一度 `decune remove` を実行してください。

削除後もボリュームが残った場合は、[保持の理由](specification.md#37-remove--rm)を確認してください。

- `volume is in use` による保護は、削除対象外のコンテナが参照している間だけです。参照がなくなった後に所有元の `remove` を再試行すると、ボリュームがデータごと削除されることがあります。
- Compose のために保持する管理対象のボリュームは、decune が所有元のワークスペースごとに名前を記録します。共有先のコンテナがなくなっても、後から所有元を `--workspace-id` で削除するときに、その記録にあるボリュームは残ります。

#### ボリュームの削除を再試行する場合

共有先でもデータが不要なことを確認してから再試行してください。一括削除の途中でエラーが出た場合は、原因を解消してから再実行し、改めて削除候補を確認してください。

`volume is in use` と警告された場合は、次の `VOLUME` を警告に表示された名前に置き換えて、停止中や未起動のコンテナも含めて参照元を確認します。

```sh
docker volume inspect VOLUME
docker ps -a --filter volume=VOLUME
```

コンテナを停止しても参照は残ります。参照元のコンテナを削除するか、そのボリュームを使わない構成で作り直してから、次の方法で再試行してください。

- decune の管理ラベルが付いたボリュームは、状態がなくても所有元の ID で `decune remove --workspace-id <ID>` を実行できます。
- Compose プロジェクトのボリュームは、設定ファイルを残したまま `decune remove <WORKSPACE>` を実行してください。`--workspace-id` や `--all-workspaces` では現在の構成を確認しないため、Compose の名前付きボリュームは残ります。パス指定でも、構成を確認できない場合や、現在の構成で `external: true` の場合は残ります。

削除対象かどうかを decune が確認できずに残したボリュームは、ほかの環境と共有しておらず、データも不要と確認できたものだけを `docker volume rm VOLUME` で削除してください。

### リポジトリを削除した後に環境を停止・削除する

任意のディレクトリで `decune status` を実行し、`WORKSPACE` 列で削除したリポジトリのパスを探します。次の例の `123456abcdef` を、同じ行の `ID` 列にある 12 桁の値に置き換えてください。

```sh
decune down --workspace-id 123456abcdef  # 停止して環境を残す
decune rm --workspace-id 123456abcdef    # この環境だけを削除する
```

削除する場合は、稼働中でも直接 `rm` を実行できます。対象の判定方法は [specification.md 3.1 節](specification.md#31-共通形式) を参照してください。

### `decune clean`

stale な decune-managed data(ワークスペースのキャッシュ / 状態 / ランタイムデータ)を workspace id 単位で確認・削除します。使用中のワークスペースと、Docker 上に再利用可能なリソースが残っているワークスペースはスキップされます。

状態に記録された Compose プロジェクトのボリュームが残っている間は、コンテナがなくても `clean` はそのワークスペースをスキップします。`--dry-run --json` では理由に `managed_resource` と表示されます。

```sh
decune clean --dry-run                             # 削除候補の確認だけ行う
decune clean --no-confirm                          # 確認なしで削除する
decune clean --include-feature-cache --no-confirm  # 共有 Feature archive cache も対象に追加する
decune clean --dry-run --json                      # 削除候補を JSON で確認する
```

既定では共有 Feature archive cache (`$XDG_CACHE_HOME/decune/features`) を削除しません。対象の判定規則と JSON スキーマの契約は [specification.md 3.8 節](specification.md#38-clean) を参照してください。

## AI エージェント向けスキル

ホストでもコンテナ内でも、次のコマンドで decune に同梱された AI コーディングエージェント向けのスキルを表示できます。

```sh
decune --skill
```

リポジトリからインストールするには、次のいずれかを実行します。

- `npx skills add knrew/decune`
- `gh skill install knrew/decune decune`

手元の decune に同梱されたスキルを使う場合は、エージェントが読み込むディレクトリに保存します。`~/.agents/skills/` を使う場合は次のようにします。

```sh
mkdir -p ~/.agents/skills/decune
decune --skill > ~/.agents/skills/decune/SKILL.md
```

`--skill` の仕様は [ホストの CLI](specification.md#31-共通形式) と [コンテナ内の CLI](specification.md#39-コンテナ内の-decune-cli) を参照してください。

## decune config

decune config は `devcontainer.json` に重ねるオーバーレイ設定です。個人環境向けの global decune config とワークスペースごとの project decune config があり、複数レイヤーの後勝ちで合成されます。

- global decune config: `$XDG_CONFIG_HOME/decune/config.toml` または `~/.config/decune/config.toml`
- project decune config: `<workspace>/.decune/config.toml`

最小例:

```toml
version = 1

[session]
shell = "/bin/zsh"

[dotfiles]
".config/nvim" = { source = "~/.config/nvim" }
```

各設定の使い方と挙動は [configuration.md](configuration.md)、ポート関連の設定は [ports.md](ports.md)、clone isolation は [clone-isolation.md](clone-isolation.md)、スキーマとマージルールは [specification.md 5 章](specification.md#5-decune-config) を参照してください。

## 安全な使い方

`decune up` は Dockerfile の命令、Compose サービスのビルド、local/OCI Feature の `install.sh`、lifecycle command、decune hook、`userEnvProbe` 対象のシェル起動ファイルを実行し得ます。`decune exec` も、実行のたびに `userEnvProbe` 対象のシェル起動ファイルを実行し得ます。信頼していないリポジトリでは、起動前に `.devcontainer/`、Compose ファイル、local Feature、マウント、認証情報、`privileged`、`capAdd`、`securityOpt`、`appPort`、Compose `ports` を確認してください。

ホスト連携は既定で無効です。global の許可を今回の起動に適用したくない場合は `decune up --no-global-config` を使います。project の `host = false` はリポジトリの変更で外れる可能性があります。

設定の編集だけでは、既存のセッションやマウントへのアクセスは失効しません。ホストでのコマンド実行、`${localEnv:…}`、bind mount の内容も確認してください。Git HTTPS の `read-only` はホストの認証情報の保存・削除を止めます。取得した資格情報でリモートに書き込めるかどうかは、その資格情報の権限によります。

[ホスト連携の設定](configuration.md#host)と[セキュリティ境界](specification.md#12-セキュリティ境界)を参照してください。

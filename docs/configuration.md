# decune config ガイド

この文書は、decune config の使い方と挙動の説明をまとめた利用者向けガイドです。スキーマ、既定値、マージルールの正は [specification.md 5 章](specification.md#5-decune-config)、変数展開は [6 章](specification.md#6-変数展開とパス解決)です。転送と公開ポートは [ports.md](ports.md)、Compose の固定名とサブネットは [clone-isolation.md](clone-isolation.md) を参照してください。

## 設定ファイルの場所と重ね合わせ

- global decune config: `$XDG_CONFIG_HOME/decune/config.toml` または `~/.config/decune/config.toml`
- project decune config: `<workspace>/.decune/config.toml`

decune config は `devcontainer.json` に対するオーバーレイであり、ベースイメージ / ビルド / Compose 定義の置き換えには使えません。個人環境の好み(dotfiles、シェル、認証情報の方針など)は global decune config に、リポジトリで共有したい設定(Feature、マウント、clone isolation など)は project decune config に置きます。project decune config は Git 管理してかまいませんが、秘密情報は設定ファイルに直接書かないでください。

設定は複数のレイヤーを重ねて合成され、基本は後勝ちです。おおまかには global decune config → `devcontainer.json` → project decune config → CLI オプションの順で後が優先されます。イメージ / Feature のメタデータを含む完全な順序は [specification.md 5.2 節](specification.md#52-マージ順序)、フィールドごとのマージルールは [5.3 節](specification.md#53-マージルール)を参照してください。

global decune config を適用したくない場合は、project decune config に `use_global_config = false` を書くか、`decune up --no-global-config` を使います。CLI オプションは一時的な強制無効化で、project decune config で再有効化できません。

ファイルは任意です。作成したファイルには冒頭に `version = 1` を書きます。

## 変更を反映するには

| 変更した設定 | 操作 |
| --- | --- |
| `session.shell`、`session.container_cli`、既存の転送先 | 次の通常の `decune up` で反映します。 |
| Feature、マウント、dotfiles、hook、環境変数のテンプレート | `decune rebuild` で反映します。警告して接続を続けた場合は前回の文脈を使います。 |
| ホスト連携の許可 | `decune rebuild` が必要です。許可の記録がない場合や SSH ソケットなどが一致しない場合も再接続できません。 |
| Compose の公開先の明示、固定名、サブネット、endpoint | `decune rebuild` で反映します。自動変更の方針だけなら次の `up` で判定します。 |

Dockerfile モードでは、ビルドコンテキストに含まれるファイルの内容も再利用の判定に使います。ワークスペース全体をビルドに渡す場合、`.decune/config.toml` をビルドで使わないなら `.dockerignore` に追加してください。含めたままだと、シェルの編集でもビルド入力が変わります。

sidecar への転送を追加すると、マウントの変更で再作成が必要になることがあります。[再利用の条件](specification.md#設定変更を検出した場合)も確認してください。

## `[host]`

ホスト連携は既定で無効です。ホストの Git ユーザー情報と HTTPS の照会を許可し、接続シェルとエディタを指定するには、global に次の設定を書きます。

```toml
version = 1

[host]
git_user = true
git_https = "read-only"

[session]
shell = "/bin/zsh"

[dotfiles]
".config/nvim" = { source = "~/.config/nvim" }

[remote_env]
EDITOR = "nvim"
```

`git_https = "read-only"` でも取得した資格情報がリモートへの書き込みを許す場合があります。SSH agent を転送するには `ssh_agent = "auto"`、GitHub CLI にトークンを渡すには `github_cli = true` を同じテーブルに追加します。コンテナの `gh` は Feature などで別途インストールしてください。

Git HTTPS、SSH agent、GitHub CLI の転送を設定した場合、Compose の sidecar は `volumes_from` で primary service のマウントを継承できません。共有するデータのボリュームを各サービスに直接指定してください。再作成する前に、そのワークスペースに接続中の `decune up` を終了してください。

シェルや dotfiles を継承したまま連携を止めたいプロジェクトでは、次のように指定します。権限と利用期間は [仕様 12.3 節](specification.md#123-credential-forwarding-と到達性)を参照してください。

```toml
version = 1
host = false
```

## `[session]`

接続に使うシェルは `shell` に指定します。以下は global の指定を解除してログインシェルから順に試し、コンテナ内の `decune status` と `decune ports` を無効にする project の例です。

```toml
version = 1

[session]
shell = false
container_cli = false
```

## `[container_env]` / `[remote_env]`

`devcontainer.json` の `containerEnv` / `remoteEnv` と同じ最終設定へ、decune config から環境変数を追加・上書きできます。どちらも `[container_env]` / `[remote_env]` というトップレベルのテーブルです。

```toml
version = 1

[container_env]
APP_ENV = "development"
API_TOKEN = "${localEnv:DECUNE_API_TOKEN}"

[remote_env]
EDITOR = "nvim"
PATH = "${containerEnv:PATH}:/workspace/bin"
```

- `[container_env]` はコンテナ作成時の環境変数です。Docker Compose-based configuration では primary service の `environment` を上書きします。
- `[remote_env]` はコンテナ内の lifecycle command、コンテナ側の decune hook、リモートシェル、`decune exec` のコマンドへ適用し、コンテナ作成時の環境変数やホスト側の decune hook には追加しません。
- ここで指定した `PATH` や `HOME` は、ホストでの `docker` の検索や接続先の選択に影響しません。`docker create` と `docker exec` で渡す値は 1 行で指定してください。名前、値、行の長さの制約は [specification.md 2.3 節](specification.md#23-環境変数の継承)を参照してください。
- global decune config → `devcontainer.json` → project decune config の順にキーごとにマージし、同じ環境変数名は後の値が優先されます。イメージメタデータを含む完全な順序は [specification.md 5.2 節](specification.md#52-マージ順序)を参照してください。Feature メタデータの `containerEnv` はイメージの `ENV` として適用され、このマージには含まれません。
- 値は文字列だけです。空文字列を設定しても下位レイヤーのキーの削除にはならず、空の値として上書きされます。
- テーブル名は `[container_env]` / `[remote_env]` だけです。`[containerEnv]` / `[remoteEnv]` や `[env.container]` / `[env.remote]` は未知のキーとしてエラーになります。
- `${localEnv:...}` など、`containerEnv` / `remoteEnv` と同じ変数展開を利用できます。`[remote_env]` の `${containerEnv:...}` は実際のコンテナ環境から解決しますが、`[container_env]` 自体から `${containerEnv:...}` を参照する構成はエラーです。
- 上の例では、ホストで `DECUNE_API_TOKEN` が未設定なら `API_TOKEN` は空文字列になります。`${localEnv:VAR:default}` と書くと、`VAR` が未設定のときだけ `default` を使い、`VAR` が空文字列なら空文字列を使います。

`[container_env]` / `[remote_env]` の設定記述は reuse hash に含まれるため、global decune config で値を追加・変更した場合も、既存のコンテナ / Compose プロジェクトには `decune rebuild` が必要です。`[container_env]` の `${localEnv:...}` は展開後の実値の digest が reuse hash に入るため、参照先の実値だけが変わった場合も rebuild が必要です。一方、`[remote_env]` は未展開のテンプレートが reuse hash に入り、参照先の実値だけが変わっても rebuild は必要ありません。

`version`、`use_global_config`、`host = false` は最初のテーブル見出しの前に置いてください。

`${localEnv:...}` 由来の値は、`devcontainer.json` の `containerEnv` / `remoteEnv` と同じように secret-sensitive value として追跡され、`[remote_env]` の `${containerEnv:...}` を介した参照でもこの追跡を引き継ぎます。ただし、`container_env` の実値はコンテナ内プロセスや Docker inspect から見えます。decune config とコンテナ環境は秘密情報の保存先として保証されません。

`userEnvProbe` の警告や lifecycle command のエラーでは、追跡した値を先頭や末尾の空白文字も含めて伏せてから、出力を抜粋します。詳しくは [specification.md 12.2 節](specification.md#122-外部コマンド実行と-redaction)を参照してください。

`decune exec` では、状態に記録した secret-sensitive な `containerEnv` のキーについて、その値の全体だけを伏せます。`"Bearer ${localEnv:TOKEN}"` のように組み合わせた値では、`${localEnv:...}` 由来の部分文字列だけが単独で出た場合は伏せません。詳しいスキーマ、展開タイミング、reuse hash の扱いは [specification.md 5.17 節](specification.md#517-container_env--remote_env)と [6 章](specification.md#6-変数展開とパス解決)を参照してください。

## `[features]`

開発用ツール、キャッシュ、転送とセットアップを project にまとめる例です。実行ファイル名と引数を配列にすると、空白を含む `two words` が一つの引数として渡ります。

```toml
version = 1

[features]
"ghcr.io/devcontainers/features/github-cli:1" = {}

[container_env]
APP_ENV = "development"

[remote_env]
PATH = "${containerEnv:PATH}:/workspace/bin"

[mounts]
"/cache" = { volume = "cache-${devcontainerId}" }
"/data" = { bind = "./data", create_dir = true, access = "rw" }

[forward.auto]
ignore = [5432]

[[forward.manual]]
container = 3000
host = 8080
label = "web"

[[hooks.after_post_create]]
command = ["./scripts/setup.sh", "two words"]
```

下位の全タグを除いて特定のタグを追加する場合は、タグなしの ID に `false` を指定します。`enabled` は Feature 自身のオプションです。

```toml
version = 1

[features]
"ghcr.io/devcontainers/features/go" = false
"ghcr.io/devcontainers/features/go:1" = { version = "1.23" }
```

## `[dotfiles]`

キーにホームからの相対パスを指定します。上の global の例では `~/.config/nvim` が読み取り専用になります。書き込みを許すには `access = "rw"` を指定します。symlink を含むディレクトリでは、参照先と同じ親ディレクトリにあるファイルも見えることがあります。[共有範囲と競合時の動作](specification.md#57-dotfiles)を確認してください。

## `[mounts]`

キーにコンテナ内の絶対パスを指定します。追加する bind は既定で読み取り専用、ボリュームは読み書き可能です。上の project の例では、ワークスペースの `data` ディレクトリがなければ作成し、コンテナの `/data` から書き込めるようにしています。

同じ配置先を上書きすると、アクセス権を含む設定全体が置き換わります。下位の宣言を外すには `"/data" = false` と書きます。ファイルやボリューム自体は残ります。

image/Dockerfile モードで名前付きボリュームを共有し、環境を削除した後もデータを残すには、最初の `decune up` より前にボリュームを作成してください。

```sh
docker volume create shared-cache
```

各ワークスペースの decune config で、作成した名前を `volume` に指定します。

```toml
version = 1

[mounts]
"/cache" = { volume = "shared-cache" }
```

global decune config で指定した名前でも、`up` が作成したボリュームは[作成元のワークスペースに属します](specification.md#102-ラベルと再利用)。後から同じ名前で `docker volume create` を実行しても所有元は変わりません。すでに管理対象なら、所有元で [`decune remove`](usage.md#decune-remove--decune-rm) を実行する前に、必要なデータをボリュームの外に退避してください。

環境ごとにボリュームを分けるには、`volume = "cache-${devcontainerId}"` のように名前に [`${devcontainerId}`](specification.md#6-変数展開とパス解決) を含めます。

Docker Compose-based configuration では、`[mounts]` は primary service(`service` で指定した Compose サービス)に decune-generated Compose override として追加されます。名前付きの `volume` は既定で Compose プロジェクトに属し、ほかのワークスペースとは共有されません。事前作成したボリュームを共有するには、Compose ファイルのトップレベル `volumes` に `volume` と同じキーで `external: true` として宣言してください。

スキーマは [specification.md 5.8 節](specification.md#58-mounts)、decune-generated Compose override での扱いは [8.7 節](specification.md#87-decune-generated-compose-override)を参照してください。

## `[[hooks.*]]`

シェルの構文を使うときは `command` に文字列を指定します。以下の例はホストのワークスペースを起点に実行します。コンテナ側の hook では `workdir` に絶対パスを指定してください。[実行順と指定できる項目](specification.md#516-hooks)も参照してください。

```toml
version = 1

[[hooks.before_initialize]]
command = "test -d scripts && test -x scripts/setup.sh"
```

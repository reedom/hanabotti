# Claude Code のセッションとアプリをつなぐ方法の検証結果

Claude Code 2.1.355、Rex 1.0.1 で、対話セッションを実際に動かして確かめた。

| 確かめたこと | 方法 | 結果 |
| --- | --- | --- |
| 質問にアプリから答える | `PermissionRequest` hook（matcher `AskUserQuestion`）が `updatedInput.answers` を返す | 作業が再開した。待っている間、端末にも選択肢が出る |
| 同上 | `PreToolUse` hook が `permissionDecision: allow` と `updatedInput.answers` を返す | 作業が再開した。待っている間、端末に選択肢は出ない |
| 許可の確認にアプリから答える | `PermissionRequest` hook が `decision.behavior: deny` と `message` を返す | 拒否と理由が伝わり、コマンドは実行されなかった。端末にも同時に確認が出る |
| 待機中のセッションを起こす | `Stop` hook に `asyncRewake: true` を付け、出来事が来たら終了コード 2 で終わる | 30 秒待機させた後、出来事を渡して 4 秒以内に次の操作を始めた |

質問への回答は `PermissionRequest` を使う。端末とアプリのどちらからでも答えられるため。

## 普段の設定での確認

`--permission-mode auto` で、オーナーの全体の hook もある状態で確かめた。

| 確かめたこと | 結果 |
| --- | --- |
| 質問を端末とアプリの両方に出す | 動いた |
| 端末で先に答える | 作業は進むが、待っている hook は終わらない。`PostToolUse` を受けて、サービスが待ちを終わらせる |
| 待機中のセッションを起こす | 動いた |
| Esc で中断する | `Stop` hook は動かず、待ち受けが始まらない。次に文を送ってターンが終わると、待ち受けも戻る |
| Rex のタブを閉じる | 待ち受けのプログラムも終わる |

## 確認が終わるときの hook

Claude Code 2.1.356 で確かめた。

| 確かめたこと | 結果 |
| --- | --- |
| Esc、または端末で「No」 | 待っている `PermissionRequest` hook に SIGTERM が届き、`Interrupt` hook も動く |
| 端末で標準の質問に答える | `PostToolUse` は動くが、待っている hook は止められない |
| 同じ Bash を並列に 2 回呼ぶ | 確認は 1 つずつ順に出る |
| バックグラウンドのサブエージェントが許可を求める | hook は動くが、主の画面には確認が出ない。hook が返した拒否と理由は、サブエージェントに届く |

## 未確認

- 数時間の待機

/** What the videos say, and for how long. `short.ts` and `long.ts` have what they show, under the same names. */
export type Scene = {
  name: string;
  seconds: number;
  /** A new line starts the second one. */
  caption: string;
  /** Made up, not filmed. The scenes that follow each other with the same picture go on in it. */
  drawn?: "opening" | "terminal" | "end";
};

const WHAT_IT_IS = "AI に任せた仕事を、あなたの判断が要るところだけに絞って届ける Mac アプリ";

/** Its first picture is the cover wherever the video is posted, so it is there from the start. */
const OPENING: Scene = { name: "opening", seconds: 1.5, caption: WHAT_IT_IS, drawn: "opening" };

export const SHORT: Scene[] = [
  OPENING,
  { name: "terminal", seconds: 6, caption: "AI を何体も動かすと、見回りが仕事になる", drawn: "terminal" },
  { name: "list", seconds: 5, caption: "だれが何をしているか、1 画面で分かる" },
  { name: "question", seconds: 14.5, caption: "質問は 1 か所に届く。答えるだけで、仕事が進む" },
  { name: "route", seconds: 12, caption: "実装も、PR も、CI の修正も、エージェントが進める" },
  { name: "reach", seconds: 8, caption: "どこまで任せるかは、自分で決める" },
  { name: "lesson", seconds: 6, caption: "任せても、後から理解が追いつく" },
  { name: "empty", seconds: 3.5, caption: "答えるものが無ければ、離れていていい" },
  { name: "end", seconds: 5, caption: WHAT_IT_IS, drawn: "end" },
];

export const LONG: Scene[] = [
  OPENING,
  { name: "terminal", seconds: 4, caption: "AI を何体も動かすと、見回りが仕事になる", drawn: "terminal" },
  { name: "unseen", seconds: 4, caption: "どれが止まっているのか、タブを開くまで分からない", drawn: "terminal" },
  { name: "list", seconds: 4.6, caption: "hanabotti は、任せた仕事を 1 つの画面に並べる" },
  { name: "goal", seconds: 10, caption: "やりたいことを書くと、担当のエージェントが付く" },
  { name: "arrives", seconds: 5.2, caption: "決められないことだけが、質問で届く" },
  { name: "background", seconds: 8, caption: "背景とおすすめが付くので、その場で判断できる" },
  { name: "sheet", seconds: 6.1, caption: "長くなる説明は、エージェントが資料にする" },
  { name: "touch", seconds: 6.2, caption: "アプリの中で開いて、触って確かめられる" },
  { name: "ask", seconds: 12.5, caption: "分からない所は、囲んで聞ける" },
  { name: "answer", seconds: 7.5, caption: "答えると、止まっていた作業が動き出す" },
  { name: "choose", seconds: 4.8, caption: "どこまで自動で進めるかは、自分で選ぶ" },
  { name: "hold", seconds: 6.6, caption: "1 つの作業だけ、手前で止めることもできる" },
  { name: "route", seconds: 8, caption: "どこまで進んだかが、線で見える" },
  { name: "tickets", seconds: 5.8, caption: "Linear のチケットも、作業に合わせて進む" },
  { name: "time", seconds: 4.6, caption: "何にどれだけかかったかは、時間の図で分かる" },
  { name: "threads", seconds: 9.3, caption: "話題ごとに、会話を分けられる" },
  { name: "between", seconds: 10.3, caption: "返事を待つ間に、別の話を進められる" },
  { name: "review", seconds: 13.5, caption: "GitHub でレビューの指摘が付くと、\nエージェントが直して返信する" },
  { name: "draft", seconds: 8.6, caption: "Slack に送る文は、下書きが届く。送るのは自分" },
  { name: "replied", seconds: 8.4, caption: "返事が来ると、エージェントが続きを始める" },
  { name: "reach", seconds: 9.5, caption: "止めておいた PR も、後から先へ進められる" },
  { name: "decided", seconds: 3.7, caption: "細かいことは、エージェントが決めて進める" },
  { name: "lesson", seconds: 8, caption: "何をなぜ決めたかは、後で読める" },
  { name: "end", seconds: 4.7, caption: WHAT_IT_IS, drawn: "end" },
  { name: "terminals", seconds: 4.2, caption: "Rex、Orca、cmux、tmux のどれでも動く", drawn: "end" },
];

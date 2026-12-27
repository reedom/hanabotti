/** What the videos say, and for how long. `short.ts` and `long.ts` have what they show, under the same names. */
export type Scene = {
  name: string;
  seconds: number;
  /** A new line starts the second one. */
  caption: string;
  /** Made up, not filmed. The scenes that follow each other with the same picture go on in it. */
  drawn?: "terminal" | "end";
};

export const SHORT: Scene[] = [
  { name: "terminal", seconds: 6, caption: "AI を何体も動かすと、見回りが仕事になる", drawn: "terminal" },
  { name: "list", seconds: 5, caption: "だれが何をしているか、1 画面で分かる" },
  { name: "question", seconds: 14.5, caption: "質問は 1 か所に届く。答えるだけで、仕事が進む" },
  { name: "route", seconds: 12, caption: "実装も、PR も、CI の修正も、エージェントが進める" },
  { name: "reach", seconds: 8, caption: "どこまで任せるかは、自分で決める" },
  { name: "lesson", seconds: 6, caption: "任せても、後から理解が追いつく" },
  { name: "empty", seconds: 3.5, caption: "答えるものが無ければ、離れていていい" },
  { name: "end", seconds: 6.5, caption: "AI に任せた仕事を、あなたの判断が要るところだけに絞って届ける Mac アプリ", drawn: "end" },
];

export const LONG: Scene[] = [
  { name: "terminal", seconds: 5.5, caption: "AI を何体も動かすと、見回りが仕事になる", drawn: "terminal" },
  { name: "unseen", seconds: 6.5, caption: "どれが止まっているのか、何を聞かれているのか、\nタブを開くまで分からない", drawn: "terminal" },
  { name: "list", seconds: 5.5, caption: "hanabotti は、任せた仕事を 1 つの画面に並べる" },
  { name: "goal", seconds: 12, caption: "やりたいことを書くと、担当のエージェントが付く" },
  { name: "faces", seconds: 5, caption: "塗った顔は対応中、目を閉じた顔は待機中" },
  { name: "read", seconds: 6, caption: "チケットとコードを読み、\n決まっていないことを洗い出す" },
  { name: "arrives", seconds: 7, caption: "決められないことだけが、質問で届く" },
  { name: "background", seconds: 19, caption: "背景とおすすめが付くので、その場で判断できる" },
  { name: "ask", seconds: 20, caption: "分からない所は、囲んで聞ける" },
  { name: "answer", seconds: 12, caption: "答えると、止まっていた作業が動き出す" },
  { name: "route", seconds: 11, caption: "作業 1 件が、線 1 本。どこまで進んだかが見える" },
  { name: "repair", seconds: 11, caption: "CI が失敗したら、エージェントが直す。\n人は何もしない" },
  { name: "reach", seconds: 8, caption: "どこまで自動で進めるかは、自分で選ぶ" },
  { name: "merge", seconds: 9, caption: "マージするのは、\nCI が通るなど、条件がそろった PR だけ" },
  { name: "stop", seconds: 5.5, caption: "いつでも、1 回押せばすべて止められる" },
  { name: "lesson", seconds: 14, caption: "聞かずに決めたことは、理由と一緒に残る" },
  { name: "understood", seconds: 6, caption: "任せても、後から理解が追いつく" },
  { name: "empty", seconds: 5, caption: "答えるものが無ければ、離れていていい" },
  { name: "end", seconds: 6.5, caption: "AI に任せた仕事を、あなたの判断が要るところだけに絞って届ける Mac アプリ", drawn: "end" },
  { name: "terminals", seconds: 4, caption: "Rex、Orca、cmux のどれでも動く", drawn: "end" },
];

/** What the video says, and for how long. `film.ts` has the scenes with the same names. */
export type Scene = { name: string; seconds: number; caption: string };

export const SCENES: Scene[] = [
  { name: "terminal", seconds: 6, caption: "AI を何体も動かすと、見回りが仕事になる" },
  { name: "list", seconds: 5, caption: "だれが何をしているか、1 画面で分かる" },
  { name: "question", seconds: 14.5, caption: "質問は 1 か所に届く。答えるだけで、仕事が進む" },
  { name: "route", seconds: 12, caption: "実装も、PR も、CI の修正も、エージェントが進める" },
  { name: "reach", seconds: 8, caption: "どこまで任せるかは、自分で決める" },
  { name: "lesson", seconds: 6, caption: "任せても、後から理解が追いつく" },
  { name: "empty", seconds: 3.5, caption: "答えるものが無ければ、離れていていい" },
  { name: "end", seconds: 6.5, caption: "AI に任せた仕事を、あなたの判断が要るところだけに絞って届ける Mac アプリ" },
];

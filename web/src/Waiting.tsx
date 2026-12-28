import { type Wait, waitEnd, waitText } from "./waits";

/** What a stopped task waits for, with the way there. */
export function Waiting({ waits }: { waits: Wait[] }) {
  if (waits.length === 0) return <p>{waitText(waits)}</p>;
  return (
    <p>
      {waits.map(({ name, href, rest }, index) => (
        <span key={`${href}:${name}`}>
          {index > 0 && "、"}
          {href === null ? name : <a href={href} {...(href.startsWith("https:") && { target: "_blank", rel: "noreferrer" })}>{name}</a>}
          {rest}
        </span>
      ))}
      {waitEnd(waits)}
    </p>
  );
}

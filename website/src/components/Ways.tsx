/**
 * The ways to connect, in the order Kriyon tries them, and which are free:
 * the home page and the relay's page show the same list, each with its own
 * words for a way.
 */
const WAYS = [
  { id: "network", name: "Same network", free: true },
  { id: "tailscale", name: "Your own Tailscale", free: true },
  { id: "relay", name: "Kriyon relay", free: false },
] as const;

type WayId = (typeof WAYS)[number]["id"];

interface WaysProps {
  /** What the relay costs, as this page knows it. */
  relayCost: string;
  /** What this page says about each way. */
  words: Record<WayId, string>;
}

export function Ways({ relayCost, words }: WaysProps) {
  const cost = { free: "FREE", paid: relayCost };
  return (
    <ol aria-label="Ways to connect" className="ways">
      {WAYS.map((way, i) => (
        <li className={way.free ? "way" : "way way-paid"} key={way.id}>
          <span aria-hidden="true" className="way-index">
            [ {String(i + 1).padStart(2, "0")} ]
          </span>
          <span className="way-name">{way.name}</span>
          <span className="way-what">{words[way.id]}</span>
          <span
            className={way.free ? "way-cost" : "way-cost way-cost-wide"}
            data-cost=""
          >
            {cost[way.free ? "free" : "paid"]}
          </span>
        </li>
      ))}
    </ol>
  );
}

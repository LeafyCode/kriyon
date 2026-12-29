import {
  BISBIG_LEGAL,
  priceInWords,
  RELAY_REFUND_DAYS,
  RELAY_SUPPORT_EMAIL,
  type RelayOffer,
} from "../lib/relay.ts";
import { ManSection } from "./ManSection.tsx";

const FREE_WAYS = [
  { name: "Same network", when: "Both devices are on the same Wi‑Fi" },
  { name: "Your own Tailscale", when: "You already run Tailscale on both" },
] as const;

const PRIVATE = [
  {
    title: "Encrypted end to end",
    text: "Only your own devices hold the keys. Traffic passes our server sealed, and we can't open it.",
  },
  {
    title: "Paired in person",
    text: "You scan a code and type six digits at your computer. The account that pays for the relay can never add a device.",
  },
  {
    title: "Sessions stay home",
    text: "Claude keeps running on your computer. Lose the connection and the session carries on without you.",
  },
] as const;

const STEPS = [
  {
    title: "Pair your phone",
    text: "In Kriyon on your computer, turn on Remote access and scan the code with the phone app.",
  },
  {
    title: "Set up our relay",
    text: "Press it in the same settings. Your browser opens so you can pick a package.",
  },
  {
    title: "Sign in on the phone",
    text: "Use the same account. Leave your computer on with Kriyon open, then go out.",
  },
] as const;

const QUESTIONS = [
  {
    title: "What if I cancel?",
    text: "Your card isn't charged again. The relay works to the end of the time you paid for, and you can undo the cancel until then.",
  },
  {
    title: "Can I get my money back?",
    text: `Ask within ${RELAY_REFUND_DAYS} days of your first payment or a yearly renewal. Asking also stops future charges.`,
  },
  {
    title: "Does a team share sessions?",
    text: "No. Each person gets a seat, and the relay only joins that person's own devices. The team gets one bill.",
  },
  {
    title: "Is there a speed limit?",
    text: "Yes. After the first 2 MB, each connection runs at up to 200 KB a second. That is plenty for a terminal.",
  },
  {
    title: "How do I pay?",
    text: "By card, on WebXPay's secure page. We never see your card number. Every payment has a receipt you can download.",
  },
] as const;

interface RelayNeedProps {
  /** The relay's lowest offer; `null` until BisBig's prices are in. */
  offer: RelayOffer | null;
}

/** Whether the visitor needs the relay at all: two of three ways are free. */
export function RelayNeed({ offer }: RelayNeedProps) {
  return (
    <ManSection id="need" name="DO I NEED IT">
      <h3 className="slash-title">Maybe not.</h3>
      <p className="relay-text">
        Kriyon connects your devices in three ways and picks the best one that
        works. Two are free. The relay is for when neither can reach your
        computer.
      </p>
      <ol aria-label="Ways to connect" className="ways">
        {FREE_WAYS.map((way, i) => (
          <li className="way" key={way.name}>
            <span aria-hidden="true" className="way-index">
              [ {String(i + 1).padStart(2, "0")} ]
            </span>
            <span className="way-name">{way.name}</span>
            <span className="way-what">{way.when}</span>
            <span className="way-cost">FREE</span>
          </li>
        ))}
        <li className="way way-paid">
          <span aria-hidden="true" className="way-index">
            [ 03 ]
          </span>
          <span className="way-name">Kriyon relay</span>
          <span className="way-what">
            You are on mobile data or a network you don't control, and want
            nothing to set up
          </span>
          <span className="way-cost way-cost-wide" data-cost="">
            {offer
              ? `FROM ${priceInWords(offer.price, offer.pkg.currency).toUpperCase()}`
              : "PAID"}
          </span>
        </li>
      </ol>
    </ManSection>
  );
}

/** What the relay can and can't see, on the site's dark band. */
export function RelayPrivate() {
  return (
    <section
      aria-labelledby="private-name"
      className="relay-private"
      id="private"
    >
      <div className="relay-private-inner">
        <h2 className="relay-private-title" id="private-name">
          It carries your session.{" "}
          <span className="relay-private-turn">It can't read it.</span>
        </h2>
        <div className="relay-points">
          {PRIVATE.map((point) => (
            <div className="relay-point" key={point.title}>
              <h3>{point.title}</h3>
              <p>{point.text}</p>
            </div>
          ))}
        </div>
      </div>
    </section>
  );
}

export function RelaySetup() {
  return (
    <ManSection id="setup" name="SET IT UP">
      <ol className="relay-points">
        {STEPS.map((step, i) => (
          <li className="relay-point" key={step.title}>
            <h3>
              {i + 1}. {step.title}
            </h3>
            <p>{step.text}</p>
          </li>
        ))}
      </ol>
    </ManSection>
  );
}

export function RelayQuestions() {
  return (
    <ManSection id="questions" name="BEFORE YOU PAY">
      <div className="relay-points relay-points-wide">
        {QUESTIONS.map((q) => (
          <div className="relay-point" key={q.title}>
            <h3>{q.title}</h3>
            <p>{q.text}</p>
          </div>
        ))}
        <div className="relay-point">
          <h3>Something else?</h3>
          <p>
            Write to{" "}
            <a href={`mailto:${RELAY_SUPPORT_EMAIL}`}>{RELAY_SUPPORT_EMAIL}</a>.
          </p>
        </div>
      </div>
      <nav aria-label="BisBig's terms" className="relay-legal">
        <span>ON BISBIG:</span>
        {BISBIG_LEGAL.map((doc) => (
          <a href={doc.href} key={doc.label} rel="noreferrer" target="_blank">
            {doc.label.toUpperCase()}
          </a>
        ))}
      </nav>
    </ManSection>
  );
}

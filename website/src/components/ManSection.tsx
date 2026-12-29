import type { ReactNode } from "react";
import { type SectionId, sectionLabel } from "../lib/sections.ts";

type ManSectionProps = {
  children: ReactNode;
  /** Panel grey instead of the page white, to separate neighbours. */
  shaded?: boolean;
} & (
  | {
      /** Its id; the man-page name in the left rail comes from `SECTIONS`. */
      id: SectionId;
      name?: undefined;
    }
  | {
      /** A section of another page: its id, and the name for the rail. */
      id: string;
      name: string;
    }
);

/** One man-page section: its name in a rail on the left, content beside it. */
export function ManSection(props: ManSectionProps) {
  const { children, id, shaded } = props;
  const name = props.name === undefined ? sectionLabel(props.id) : props.name;
  return (
    <section
      aria-labelledby={`${id}-name`}
      className={shaded ? "man man-shaded" : "man"}
      id={id}
    >
      <h2 className="man-name" id={`${id}-name`}>
        {name}
      </h2>
      <div className="man-body" data-reveal="">
        {children}
      </div>
    </section>
  );
}

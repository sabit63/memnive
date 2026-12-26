import type { ReactElement, ReactNode } from "react";

export function PanelHeading({
  title,
  children,
}: {
  readonly title: ReactNode;
  readonly children?: ReactNode;
}): ReactElement {
  return (
    <div className="panel-heading">
      {typeof title === "string" ? <h2>{title}</h2> : title}
      {children}
    </div>
  );
}

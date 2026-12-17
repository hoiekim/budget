import { ReactNode } from "react";
import { GraphLabel, Range } from ".";

/** How many bands the horizontal lines divide the graph into. */
export const GRID_ROWS = 4;

interface Props {
  range: Range;
  labelX: GraphLabel;
  labelY: GraphLabel;
}

/** The amounts of the horizontal lines, top first, as `labelY` names them. */
export const getLabelsY = (labelY: GraphLabel, range: Range) => {
  const labels: (string | undefined)[] = [];
  for (let i = GRID_ROWS - 1; 0 <= i; i--) labels.push(labelY.get(i, GRID_ROWS, range.y));
  return labels;
};

/**
 * The horizontal lines, across the whole graph: under the amounts as well as
 * the plot, so each amount sits on its line while the data stay in the plot.
 */
export const GridRows = () => {
  const rows: ReactNode[] = [];
  for (let i = GRID_ROWS - 1; 0 <= i; i--) rows.push(<div key={i} />);
  return <div className="horizontal">{rows}</div>;
};

/** The vertical lines behind the data, with the dates along them. */
const Grid = ({ range, labelX, labelY }: Props) => {
  const bottomLabels: ReactNode[] = [];

  const N = 6;
  for (let i = N - 1; 0 <= i; i--) {
    const labelDiv = <div key={i}>{i === N - 1 ? "" : labelX.get(i, N, range.x)}</div>;
    bottomLabels.push(labelDiv);
  }

  const verticalDirection = labelY.direction === "bottom" ? "bottom" : "top";

  return (
    <div className="Grid">
      <div className={`vertical ${verticalDirection}`}>{bottomLabels}</div>
    </div>
  );
};

export default Grid;

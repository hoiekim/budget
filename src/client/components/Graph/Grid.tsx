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
 * The lines behind the data, with the dates along them. The amounts sit
 * beside the plot instead (`getLabelsY`), where the data can't run under them.
 */
const Grid = ({ range, labelX, labelY }: Props) => {
  const horizontalLineDivs: ReactNode[] = [];
  for (let i = GRID_ROWS - 1; 0 <= i; i--) horizontalLineDivs.push(<div key={i} />);

  const bottomLabels: ReactNode[] = [];

  const N = 6;
  for (let i = N - 1; 0 <= i; i--) {
    const labelDiv = <div key={i}>{i === N - 1 ? "" : labelX.get(i, N, range.x)}</div>;
    bottomLabels.push(labelDiv);
  }

  const verticalDirection = labelY.direction === "bottom" ? "bottom" : "top";

  return (
    <div className="Grid">
      <div className="horizontal">{horizontalLineDivs}</div>
      <div className={`vertical ${verticalDirection}`}>{bottomLabels}</div>
    </div>
  );
};

export default Grid;

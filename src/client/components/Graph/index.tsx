import Grid, { getLabelsY } from "./Grid";
import Line from "./Line";
import Area from "./Area";
import Dot from "./Dot";
import { GraphInput, GraphLabel, getGraphData } from "./lib";
import "./index.css";

export * from "./lib";

interface Props {
  input: GraphInput;
  labelX?: GraphLabel;
  labelY?: GraphLabel;
  memoryKey?: string;
  height?: number;
}

export const Graph = ({
  input,
  labelX = new GraphLabel(),
  labelY = new GraphLabel(),
  memoryKey,
  height = 100,
}: Props) => {
  const { lines, areas, points, range, labelDirectionX, labelDirectionY } = getGraphData(input);
  if (labelDirectionX) labelX.direction = labelDirectionX;
  if (labelDirectionY) labelY.direction = labelDirectionY;

  const lineElements = lines?.map(({ points, color, type, strokeType }, i) => {
    return (
      <Line
        key={`graphLine_${i}`}
        points={points}
        color={color}
        type={type}
        strokeType={strokeType}
        memoryKey={`${memoryKey}_${i}`}
        height={height}
      />
    );
  });

  const areaElements = areas?.map(({ upperBound, lowerBound, color, type }, i) => {
    return (
      <Area
        key={`graphArea_${i}`}
        upperBound={upperBound}
        lowerBound={lowerBound}
        color={color}
        type={type}
        memoryKey={`${memoryKey}_area`}
        height={height}
      />
    );
  });

  const pointElements = points?.map(({ point, color, guideX, guideY }, i) => {
    return (
      <Dot
        key={`graphPoint_${i}`}
        point={point}
        color={color}
        guideX={guideX}
        guideY={guideY}
        memoryKey={`${memoryKey}_point`}
        height={height}
      />
    );
  });

  // The amounts get a column of their own beside the plot, on the side
  // `labelX` names, so a line or area never runs under them.
  const labelsY = getLabelsY(labelY, range);
  const side = labelX.direction === "right" ? "right" : "left";

  return (
    <div className={`Graph ${side}`} style={{ height }}>
      {labelsY.some((label) => !!label) && (
        <div className="labelsY">
          {labelsY.map((label, i) => (
            <div key={i}>
              <span>{label}</span>
            </div>
          ))}
        </div>
      )}
      <div className="plot">
        <Grid range={range} labelX={labelX} labelY={labelY} />
        {areaElements}
        {lineElements}
        {pointElements}
      </div>
    </div>
  );
};

import { ChangeEventHandler, Dispatch, SetStateAction } from "react";
import { LocalDate, ViewDate, getDateString } from "client/common";
import { KeyValue, Properties, Property, PropertyLabel, Row, ToggleInput } from "client/components";
import RadioInputs from "./RadioInputs";
import "./index.css";

/** The options that hold for a whole budget: its sections and categories follow it. */
export interface BudgetOptions {
  isIncome: boolean;
  isInfinite: boolean;
  rollOver: boolean;
  rollOverStartDate: Date;
}

interface Props {
  name: string;
  setName: (name: string) => void;
  options: BudgetOptions;
  setOptions: Dispatch<SetStateAction<BudgetOptions>>;
}

export const BudgetProperties = ({ name, setName, options, setOptions }: Props) => {
  const { isIncome, isInfinite, rollOver, rollOverStartDate } = options;

  const onChangeRollDate: ChangeEventHandler<HTMLInputElement> = (e) => {
    if (!e.target.value) return;
    const inputDate = new LocalDate(e.target.value);
    // Roll over counts from the start of a month, as capacities do.
    const rollOverStartDate = new ViewDate("month", inputDate).getStartDate();
    setOptions((o) => ({ ...o, rollOverStartDate }));
  };

  return (
    <Properties className="BudgetProperties">
      <PropertyLabel>Budget&nbsp;Details</PropertyLabel>
      <Property>
        <KeyValue name="Name">
          <input
            type="text"
            aria-label="Budget name"
            placeholder="Name"
            value={name}
            onChange={(e) => setName(e.target.value)}
          />
        </KeyValue>
      </Property>
      <PropertyLabel>Budget type</PropertyLabel>
      <Property>
        <RadioInputs
          checkedOptionId={isIncome ? "income" : "expense"}
          name="incomeOrExpense"
          options={[
            { id: "expense", label: "Expense" },
            { id: "income", label: "Income" },
          ]}
          onChange={(e) => {
            const isIncome = e.target.id === "income";
            setOptions((o) => ({ ...o, isIncome }));
          }}
        />
      </Property>
      <PropertyLabel>Limit</PropertyLabel>
      <Property>
        <Row>
          <span>Limited budget</span>
          <ToggleInput
            aria-label="Limited budget"
            checked={!isInfinite}
            onChange={(e) => {
              const isInfinite = !e.target.checked;
              setOptions((o) => ({ ...o, isInfinite }));
            }}
          />
        </Row>
        {!isInfinite && (
          <Row>
            <span>Rolls over to the next month</span>
            <ToggleInput
              aria-label="Rolls over to the next month"
              checked={rollOver}
              onChange={(e) => {
                const rollOver = e.target.checked;
                setOptions((o) => ({ ...o, rollOver }));
              }}
            />
          </Row>
        )}
        {!isInfinite && rollOver && (
          <Row>
            <span>Rolls over from&nbsp;</span>
            <div>
              <input
                type="date"
                value={getDateString(rollOverStartDate)}
                onChange={onChangeRollDate}
                aria-label="Roll over start date"
              />
            </div>
          </Row>
        )}
      </Property>
    </Properties>
  );
};

import { Dispatch, SetStateAction, useEffect, useRef, useState } from "react";
import { currencyCodeToSymbol, numberToCommaString } from "client/common";
import { useReorder } from "client";
import {
  AddButton,
  ChevronDownIcon,
  ChevronUpIcon,
  CapacityNumberInput,
  CloseIcon,
} from "client/components";
import {
  BudgetDraft,
  DraftNode,
  FamilyOrder,
  addCategory,
  addSection,
  childrenOf,
  removeNode,
  renameNode,
  setAmount,
  valueOf,
} from "./lib";

interface Props {
  draft: BudgetDraft;
  setDraft: Dispatch<SetStateAction<BudgetDraft | undefined>>;
  /** How the sections and categories are arranged, shared with the chart. */
  order: FamilyOrder;
  /** Each row's colour in the chart, for its swatch; none when there is no chart. */
  colors?: Map<string, string>;
  /** The period the amounts are shown and edited for: the one the cursor is in. */
  period: string;
  /** The cursor's month, as the label above the rows names it. */
  monthLabel: string;
  iso_currency_code: string;
  /** A row to bring into view on opening: an old link to a section's or category's settings. */
  focusId?: string;
}

type Update = (update: (draft: BudgetDraft) => BudgetDraft) => void;
/** Adds a row, and puts the cursor in its name field. */
type Add = (add: (draft: BudgetDraft) => [BudgetDraft, string]) => void;

interface RowProps {
  node: DraftNode;
  draft: BudgetDraft;
  update: Update;
  add: Add;
  order: FamilyOrder;
  colors?: Map<string, string>;
  period: string;
  iso_currency_code: string;
  onSetOrder?: Dispatch<SetStateAction<string[]>>;
}

/** The colour a row's layer has in the chart above, so the rows read as its legend. */
const Swatch = ({ color }: { color?: string }) =>
  color ? <span className="swatch" style={{ backgroundColor: color }} aria-hidden="true" /> : null;

const ReorderHandle = ({
  reorder,
  label,
}: {
  reorder: ReturnType<typeof useReorder>;
  label: string;
}) => (
  <button
    className="reorderHandle"
    aria-label={label}
    draggable={true}
    onDragStart={reorder.onDragStart}
    onDragEnd={reorder.onDragEnd}
    onTouchStart={reorder.onTouchHandleStart}
    onTouchEnd={reorder.onTouchHandleEnd}
    onGotPointerCapture={reorder.onGotPointerCapture}
    onClick={(e) => e.preventDefault()}
    style={{ touchAction: "none" }}
  >
    <div className="reorderIcon">
      <ChevronUpIcon size={8} />
      <ChevronDownIcon size={8} />
    </div>
  </button>
);

/**
 * A row's monthly amount for the period on screen: a field, or — for a
 * total that adds up from the rows under it — the sum, which isn't edited.
 */
const Amount = ({ node, draft, update, period, iso_currency_code }: RowProps) => {
  const symbol = currencyCodeToSymbol(iso_currency_code);
  const isDerived = node.kind !== "category" && draft.isSynced && childrenOf(draft, node).length > 0;
  const value = valueOf(draft, node, period);
  const kindLabel = node.kind === "section" ? "Section" : "Category";
  if (isDerived) {
    return (
      <span className="amount derived" title="Sum of its categories">
        <span className="smallText">sum&nbsp;</span>
        {symbol}
        {numberToCommaString(value, 0)}
      </span>
    );
  }
  return (
    <span className="amount">
      <span className="smallText">{symbol}</span>
      <CapacityNumberInput
        aria-label={`${kindLabel} ${node.name || "without a name"} amount per month`}
        value={value}
        setValue={(amount) => update((d) => setAmount(d, node.id, period, Math.abs(amount)))}
        normalize={(n) => Math.floor(Math.abs(n))}
      />
    </span>
  );
};

const CategoryRow = (props: RowProps) => {
  const { node, draft, update, colors, onSetOrder } = props;
  // Inside a section card, which reorders too: each list is a group.
  const reorder = useReorder(node.id, onSetOrder, `categories_${node.parentId}`);
  const classes = ["CategoryEditor"];
  if (reorder.isDragging) classes.push("dragging");
  return (
    <div
      className={classes.join(" ")}
      data-id={node.id}
      onDragEnter={reorder.onDragEnter}
      onDragOver={(e) => e.preventDefault()}
      onPointerEnter={reorder.onPointerEnter}
    >
      {onSetOrder ? (
        <ReorderHandle reorder={reorder} label={`Move category ${node.name}`} />
      ) : (
        <span className="reorderHandle placeholder" />
      )}
      <Swatch color={colors?.get(node.id)} />
      <input
        className="name"
        aria-label="Category name"
        placeholder="Category name"
        value={node.name}
        onChange={(e) => update((d) => renameNode(d, node.id, e.target.value))}
      />
      {!draft.isInfinite && <Amount {...props} />}
      <button
        className="remove"
        aria-label={`Remove category ${node.name}`}
        onClick={() => update((d) => removeNode(d, node.id))}
      >
        <CloseIcon size={10} />
      </button>
    </div>
  );
};

const SectionCard = (props: RowProps) => {
  const { node, draft, update, add, order, colors, period, iso_currency_code, onSetOrder } = props;
  const reorder = useReorder(node.id, onSetOrder, "sections");

  // The same order the budget's page shows its categories in.
  const categories = order.categoriesOf(node.id);
  const setCategoriesOrder = order.setCategoriesOrder(node.id);

  const symbol = currencyCodeToSymbol(iso_currency_code);
  const ownAmount = valueOf(draft, node, period);
  const categoriesTotal = categories.reduce((sum, c) => sum + valueOf(draft, c, period), 0);
  const showAllocation =
    !draft.isInfinite && !draft.isSynced && categories.length > 0 && categoriesTotal !== ownAmount;

  const classes = ["SectionCard"];
  if (reorder.isDragging) classes.push("dragging");

  return (
    <div
      className={classes.join(" ")}
      data-id={node.id}
      onDragEnter={reorder.onDragEnter}
      onDragOver={(e) => e.preventDefault()}
      onPointerEnter={reorder.onPointerEnter}
    >
      <div className="sectionRow">
        {onSetOrder ? (
          <ReorderHandle reorder={reorder} label={`Move section ${node.name}`} />
        ) : (
          <span className="reorderHandle placeholder" />
        )}
        <Swatch color={colors?.get(node.id)} />
        <input
          className="name"
          aria-label="Section name"
          placeholder="Section name"
          value={node.name}
          onChange={(e) => update((d) => renameNode(d, node.id, e.target.value))}
        />
        {!draft.isInfinite && <Amount {...props} />}
        <button
          className="remove"
          aria-label={`Remove section ${node.name}`}
          onClick={() => update((d) => removeNode(d, node.id))}
        >
          <CloseIcon size={10} />
        </button>
      </div>
      {showAllocation && (
        <div className="allocation smallText">
          Categories add up to {symbol}
          {numberToCommaString(categoriesTotal, 0)}
        </div>
      )}
      {categories.map((category) => (
        <CategoryRow
          key={category.id}
          {...props}
          node={category}
          onSetOrder={category.isNew ? undefined : setCategoriesOrder}
        />
      ))}
      <button className="addCategory" onClick={() => add((d) => addCategory(d, node.id))}>
        Add category
      </button>
    </div>
  );
};

/**
 * The budget's sections, each a card holding its categories: rename,
 * reorder, add and remove them, and set their amounts for the period on
 * screen. Adds and removes take effect on Save; reordering is a view
 * preference and applies at once, as it does on the Budgets page.
 */
export const FamilyEditor = ({
  draft,
  setDraft,
  order,
  colors,
  period,
  monthLabel,
  iso_currency_code,
  focusId,
}: Props) => {
  const update: Update = (fn) => setDraft((d) => d && fn(d));

  const [addedId, setAddedId] = useState<string>();
  const add: Add = (fn) => {
    const [next, id] = fn(draft);
    setDraft(next);
    setAddedId(id);
  };

  const { sections } = order;

  const divRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!focusId) return;
    const row = divRef.current?.querySelector<HTMLElement>(`[data-id="${CSS.escape(focusId)}"]`);
    row?.scrollIntoView({ block: "center" });
    row?.querySelector<HTMLInputElement>("input.name")?.focus({ preventScroll: true });
  }, [focusId]);

  useEffect(() => {
    if (!addedId) return;
    const row = divRef.current?.querySelector<HTMLElement>(`[data-id="${CSS.escape(addedId)}"]`);
    row?.querySelector<HTMLInputElement>("input.name")?.focus();
  }, [addedId]);

  return (
    <div className="FamilyEditor" ref={divRef}>
      <div className="label">
        <span>Sections &amp; categories</span>
        {!draft.isInfinite && <span className="smallText">Amounts for {monthLabel}</span>}
      </div>
      {sections.map((section) => (
        <SectionCard
          key={section.id}
          node={section}
          draft={draft}
          update={update}
          add={add}
          order={order}
          colors={colors}
          period={period}
          iso_currency_code={iso_currency_code}
          onSetOrder={section.isNew ? undefined : order.setSectionsOrder}
        />
      ))}
      {!sections.length && (
        <div className="empty smallText">
          No sections yet. A section groups categories, like “Housing” for rent and utilities.
        </div>
      )}
      <AddButton className="addSection" onClick={() => add(addSection)}>
        Add&nbsp;section
      </AddButton>
    </div>
  );
};

import { afterEach, describe, expect, it } from "bun:test";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { resetDom } from "test-render";
import { useLocalStorageState, writeLocalStorage } from "./cache";

afterEach(() => {
  cleanup();
  resetDom();
  held = [];
});

const KEY = "categoriesOrder_S";

/** Every value a reader rendered with, in order. */
let held: string[][] = [];

/** A reader of `KEY` that shows what it holds and can write a new order. */
const Reader = ({ label, next }: { label: string; next: string[] }) => {
  const [order, setOrder] = useLocalStorageState<string[]>(KEY, []);
  held.push(order);
  return (
    <div>
      <output aria-label={label}>{order.join(",")}</output>
      <button onClick={() => setOrder(next)}>{`write ${label}`}</button>
    </div>
  );
};

/** Lets queued write notices reach the readers. */
const settle = () => act(async () => {});

describe("useLocalStorageState", () => {
  it("shows a write to its key from another reader in the same tab", async () => {
    render(
      <>
        <Reader label="detail" next={["R", "U"]} />
        <Reader label="settings" next={["U", "R"]} />
      </>,
    );

    act(() => {
      fireEvent.click(screen.getByText("write settings"));
    });
    await settle();
    expect(screen.getByLabelText("detail").textContent).toBe("U,R");
    expect(screen.getByLabelText("settings").textContent).toBe("U,R");
    expect(window.localStorage.getItem(KEY)).toBe(JSON.stringify(["U", "R"]));
  });

  it("shows a write made with writeLocalStorage", async () => {
    render(<Reader label="detail" next={[]} />);

    writeLocalStorage(KEY, JSON.stringify(["R"]));
    await settle();
    expect(screen.getByLabelText("detail").textContent).toBe("R");
  });

  it("keeps the very value it holds when what was written is the same", async () => {
    const next = ["R"];
    render(<Reader label="detail" next={next} />);
    act(() => {
      fireEvent.click(screen.getByText("write detail"));
    });
    // Its own write's notice and a repeat of it: neither swaps in a parsed
    // copy, so effects that depend on the value don't run again.
    await settle();
    writeLocalStorage(KEY, JSON.stringify(["R"]));
    await settle();
    expect(held.at(-1)).toBe(next);
  });

  it("keeps the very value it holds when the key is changed and changed back", async () => {
    const next = ["R"];
    render(<Reader label="detail" next={next} />);
    act(() => {
      fireEvent.click(screen.getByText("write detail"));
    });
    await settle();

    // Two writes from elsewhere before either is heard: by the time the
    // notices arrive, the key holds what the reader already has.
    writeLocalStorage(KEY, JSON.stringify(["U"]));
    writeLocalStorage(KEY, JSON.stringify(["R"]));
    await settle();
    expect(held.at(-1)).toBe(next);
  });

  it("ignores writes to other keys", async () => {
    render(<Reader label="detail" next={[]} />);

    writeLocalStorage("categoriesOrder_F", JSON.stringify(["G"]));
    await settle();
    expect(screen.getByLabelText("detail").textContent).toBe("");
  });
});

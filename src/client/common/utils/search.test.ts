import { test, expect } from "bun:test";
import { matchesSearch } from "./search";

test("matchesSearch ignores case on both sides", () => {
  expect(matchesSearch("Banana", "banana")).toBe(true);
  expect(matchesSearch("banana", "BaNaNa")).toBe(true);
});

test("matchesSearch matches a substring of a longer word or phrase", () => {
  expect(matchesSearch("costco", "Costco Gas")).toBe(true);
  expect(matchesSearch("apple", "Pineapple")).toBe(true);
  expect(matchesSearch("roy's", "Roy's Station Coffee")).toBe(true);
});

test("matchesSearch tolerates a typo on a word of the document", () => {
  expect(matchesSearch("Appple", "An Apple Juice")).toBe(true);
  expect(matchesSearch("costo", "Costco Gas")).toBe(true);
});

test("matchesSearch rejects a document that only shares letters with the query", () => {
  expect(matchesSearch("zzzznomatch", "Amazon Canopy Dyper Shop Groceries Checking")).toBe(false);
  expect(matchesSearch("costco", "U.S. Post Office Shipping Checking")).toBe(false);
  expect(matchesSearch("Apple", "I love lemon")).toBe(false);
  expect(matchesSearch("cotsco", "Costco")).toBe(false);
});

test("matchesSearch requires every term of a multi-word query", () => {
  expect(matchesSearch("costco gas", "Costco Gas Station")).toBe(true);
  expect(matchesSearch("costco gas", "Costco Wholesale")).toBe(false);
});

test("matchesSearch treats a blank query as matching everything", () => {
  expect(matchesSearch("", "anything")).toBe(true);
  expect(matchesSearch("   ", "anything")).toBe(true);
});

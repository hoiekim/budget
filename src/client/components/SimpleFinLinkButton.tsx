import { ReactNode } from "react";
import { ItemProvider, ItemStatus } from "client/common";
import { PublicTokenPostResponse } from "client/common";
import { Data, Item, ItemDictionary, useAppContext, call, useSync, indexedDb } from "client";

interface Props {
  children?: ReactNode;
}

export const SimpleFinLinkButton = ({ children }: Props) => {
  const { setData } = useAppContext();
  const { sync } = useSync();

  const onClick = () => {
    const public_token = prompt("Enter setup token");
    if (!public_token) return;
    const params = new URLSearchParams({ provider: ItemProvider.SIMPLE_FIN });
    call
      .post<PublicTokenPostResponse>(`/api/public-token?${params.toString()}`, {
        public_token,
      })
      .then((r) => {
        const { status, body, message } = r;
        if (status === "success" && body?.item) {
          const item = body.item;
          setData((oldData) => {
            const newData = new Data(oldData);
            const newItems = new ItemDictionary(newData.items);
            const newItem = new Item({ ...item, status: ItemStatus.OK });
            indexedDb.save(newItem).catch(console.error);
            newItems.set(item.item_id, newItem);
            newData.items = newItems;
            return newData;
          });
          setTimeout(sync, 1000);
        } else {
          console.error("Failed to connect SimpleFin:", message);
        }
      })
      .catch((error) => {
        console.error("Failed to connect SimpleFin:", error);
      });
  };

  return <button onClick={onClick}>{children}</button>;
};

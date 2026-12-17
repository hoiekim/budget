import { ButtonHTMLAttributes, MouseEventHandler } from "react";
import "./index.css";

type Props = {
  onEdit: MouseEventHandler<HTMLButtonElement>;
} & ButtonHTMLAttributes<HTMLButtonElement>;

const EditButton = ({ onEdit, className, type: _type, ...rest }: Props) => {
  const _className = ["EditButton", "big", className].filter(Boolean).join(" ");
  return (
    <div className={_className}>
      <button
        aria-label="Edit"
        onClick={(e) => {
          e.preventDefault();
          e.stopPropagation();
          onEdit(e);
        }}
        {...rest}
      >
        <span className="rotate90deg" style={{ letterSpacing: "-1px" }}>
          ✎
        </span>
      </button>
    </div>
  );
};

export default EditButton;

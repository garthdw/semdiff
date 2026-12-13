import React from "react";
import { Button } from "./Button";

export function Save({ onSave, disabled }: Props) {
  return <Button variant="primary" disabled={disabled} onClick={onSave}>Save</Button>;
}

export function Cancel({ onCancel }: Props) {
  return (
    <Button
      size="small"
      variant="secondary"
      onClick={onCancel}
    >
      Cancel
    </Button>
  );
}

export function Delete({ onDelete }: Props) {
  return (
    <Button
      size="small"
      variant="danger"
      onClick={onDelete}
      aria-label="Delete item"
    >
      Delete
    </Button>
  );
}

export function Add({ onAdd }: Props) {
  return (
    <Button
      onClick={onAdd}
      variant="primary"
      loading={false}
    >
      Add
    </Button>
  );
}

export function Label({ text }: Props) {
  return <span className="btn btn-primary">{text}</span>;
}

export function Field({ id, name, ...rest }: Props) {
  return <input name={name} {...rest} id={id} />;
}

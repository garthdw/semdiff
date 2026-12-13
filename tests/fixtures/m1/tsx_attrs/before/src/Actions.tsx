import React from "react";
import { Button } from "./Button";

export function Save({ onSave, disabled }: Props) {
  return <Button onClick={onSave} variant="primary" disabled={disabled}>Save</Button>;
}

export function Cancel({ onCancel }: Props) {
  return (
    <Button
      onClick={onCancel}
      variant="secondary"
      size="small"
    >
      Cancel
    </Button>
  );
}

export function Delete({ onDelete }: Props) {
  return (
    <Button
      onClick={onDelete}
      variant="danger"
      size="small"
    >
      Delete
    </Button>
  );
}

export function Add({ onAdd }: Props) {
  return <Button onClick={onAdd} variant="primary">Add</Button>;
}

export function Label({ text }: Props) {
  return <span className="btn">{text}</span>;
}

export function Field({ id, name, ...rest }: Props) {
  return <input {...rest} id={id} name={name} />;
}

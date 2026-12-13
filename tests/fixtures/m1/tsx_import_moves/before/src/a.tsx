import React from "react";
import { Button } from "./Button";

export function Save({ onSave }: Props) {
  return <Button onClick={onSave}>Save</Button>;
}

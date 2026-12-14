export function RemoveButton({ item, onRemove }: ItemProps) {
  return (
    <Button variant="plain" onClick={onRemove}>Remove</Button>
  );
}

export function saveItem(item: Item) {
  return request("/items", { method: "POST", body: item.text });
}

export function ClearButton({ onClear }: CartProps) {
  return (
    <Button compact variant="plain" onClick={onClear}>Clear</Button>
  );
}

export function EditButton({ item, onEdit }: ItemProps) {
  return (
    <Button
      variant="plain"
      onClick={onEdit}
      aria-label={item.name}
    >
      Edit
    </Button>
  );
}

export function SaveButton({ onSave }: CartProps) {
  return (
    <Button
      variant="plain"
      onClick={onSave}
      title="Save"
    >
      Save
    </Button>
  );
}

export function Save({ onSave, disabled }: Props) {
  return <Button variant="primary" disabled={disabled} onClick={onSave}>Save</Button>;
}

export function Cancel({ onCancel }: Props) {
  return (
    <Button
      variant="secondary"
      onClick={onCancel}
    >
      Cancel
    </Button>
  );
}

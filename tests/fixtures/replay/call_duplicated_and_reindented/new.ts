export class Panel extends Component {
  constructor(owner: Component, id: string, widgetOptions: WidgetOptions) {
      new KeyboardShortcutListeners(this, 'InteractionHandler', {
        options: panelOptions,
        keyTable,
      });
    new KeyboardShortcutListeners(this, 'InteractionHandler', {
      options: panelOptions,
      keyTable,
    });
  }
}

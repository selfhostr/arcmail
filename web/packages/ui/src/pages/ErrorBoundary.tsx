// Dernier rempart, au-dessus du routeur : une erreur d'affichage montre la page d'erreur au lieu d'une page blanche.
import { Component, type ReactNode } from 'react';
import { ErrorView } from './ErrorView.tsx';

export class ErrorBoundary extends Component<{ children: ReactNode }, { error: unknown; failed: boolean }> {
  state = { error: null as unknown, failed: false };
  static getDerivedStateFromError(error: unknown) {
    return { error, failed: true };
  }
  componentDidCatch(error: unknown) {
    console.error('render error', error instanceof Error ? error.name : typeof error);
  }
  render() {
    return this.state.failed ? <ErrorView error={this.state.error} /> : this.props.children;
  }
}

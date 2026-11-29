// The picker of a file field (`FieldKind::File`): a folder when the driver
// marks the field `directory` (a LanceDB database is a directory), a file
// otherwise. The kind stays `file` either way, so older apps show their file
// picker and the path can still be typed.
import type { Field } from '../api/types';

export interface PickerOptions {
  multiple: false;
  directory: boolean;
}

export function pickerOptions(f: Pick<Field, 'directory'>): PickerOptions {
  return { multiple: false, directory: !!f.directory };
}

const FOREGROUND_THRESHOLD: f32 = 0.5;
const SUPPORT_THRESHOLD: f32 = 0.05;
const SECOND_REGION_SHARE: f32 = 0.15;
const SECOND_REGION_FRAME_SHARE: f32 = 0.01;

/// Person probability (0..1) on a grid of its own size, independent of the frame size.
/// `matte` marks a matting model's output: already a soft alpha with real edges, not a coarse probability.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mask {
    pub width: usize,
    pub height: usize,
    pub values: Vec<f32>,
    pub matte: bool,
    /// The outline already sits on the person, trimming it would cut into them.
    pub tight: bool,
}

impl Mask {
    pub fn new(width: usize, height: usize, values: Vec<f32>) -> Mask {
        assert_eq!(values.len(), width * height, "mask values match its size");
        Mask {
            width,
            height,
            values,
            matte: false,
            tight: false,
        }
    }

    pub fn filled(width: usize, height: usize, value: f32) -> Mask {
        Mask::new(width, height, vec![value; width * height])
    }

    pub fn into_matte(self) -> Mask {
        Mask {
            matte: true,
            ..self
        }
    }

    pub fn into_tight(self) -> Mask {
        Mask {
            tight: true,
            ..self
        }
    }

    pub fn from_fn(width: usize, height: usize, person: impl Fn(f32, f32) -> f32) -> Mask {
        let values = (0..width * height)
            .map(|index| {
                person(
                    ((index % width) as f32 + 0.5) / width as f32,
                    ((index / width) as f32 + 0.5) / height as f32,
                )
            })
            .collect();
        Mask::new(width, height, values)
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn resampled(&self, width: usize, height: usize) -> Vec<f32> {
        let mut output = Vec::new();
        self.resampled_into(width, height, &mut output);
        output
    }

    pub(crate) fn resampled_into(&self, width: usize, height: usize, output: &mut Vec<f32>) {
        let (across, down) = (axis(width, self.width), axis(height, self.height));
        output.clear();
        output.reserve(width * height);
        for row in 0..height {
            let (top, bottom, vertical) = (
                down.first[row] * self.width,
                down.second[row] * self.width,
                down.weight[row],
            );
            for column in 0..width {
                let (left, right, horizontal) = (
                    across.first[column],
                    across.second[column],
                    across.weight[column],
                );
                let upper = self.values[top + left] * (1. - horizontal)
                    + self.values[top + right] * horizontal;
                let lower = self.values[bottom + left] * (1. - horizontal)
                    + self.values[bottom + right] * horizontal;
                output.push(upper * (1. - vertical) + lower * vertical);
            }
        }
    }

    /// Keep the largest connected person region (plus any large secondary person
    /// and touching soft fringe), fill enclosed holes, and drop detached small islands.
    pub fn clean_shape(&mut self) {
        if self.is_empty() || self.width == 0 || self.height == 0 {
            return;
        }
        let width = self.width;
        let height = self.height;
        let total_cells = width * height;
        let mut labels = vec![0u32; total_cells];
        let mut component_sizes: Vec<usize> = Vec::new();
        let mut stack: Vec<usize> = Vec::new();
        let mut largest_size = 0usize;

        for start in 0..total_cells {
            if labels[start] != 0 || self.values[start] < FOREGROUND_THRESHOLD {
                continue;
            }
            let label = (component_sizes.len() + 1) as u32;
            labels[start] = label;
            stack.push(start);
            let mut component_size = 0usize;
            while let Some(current) = stack.pop() {
                component_size += 1;
                let current_row = current / width;
                let current_column = current % width;
                let row_start = current_row.saturating_sub(1);
                let row_end = (current_row + 1).min(height - 1);
                let column_start = current_column.saturating_sub(1);
                let column_end = (current_column + 1).min(width - 1);
                for neighbor_row in row_start..=row_end {
                    for neighbor_column in column_start..=column_end {
                        let neighbor = neighbor_row * width + neighbor_column;
                        if labels[neighbor] == 0 && self.values[neighbor] >= FOREGROUND_THRESHOLD {
                            labels[neighbor] = label;
                            stack.push(neighbor);
                        }
                    }
                }
            }
            largest_size = largest_size.max(component_size);
            component_sizes.push(component_size);
        }

        if largest_size == 0 {
            return;
        }

        let minimum_secondary_size = (largest_size as f32 * SECOND_REGION_SHARE)
            .max(total_cells as f32 * SECOND_REGION_FRAME_SHARE);
        let mut keep_component = vec![false; component_sizes.len() + 1];
        for (component_index, &component_size) in component_sizes.iter().enumerate() {
            if component_size == largest_size || component_size as f32 >= minimum_secondary_size {
                keep_component[component_index + 1] = true;
            }
        }

        let mut kept = vec![false; total_cells];
        for index in 0..total_cells {
            let label = labels[index] as usize;
            if label != 0 && keep_component[label] {
                kept[index] = true;
                stack.push(index);
            }
        }
        while let Some(current) = stack.pop() {
            let current_row = current / width;
            let current_column = current % width;
            let row_start = current_row.saturating_sub(1);
            let row_end = (current_row + 1).min(height - 1);
            let column_start = current_column.saturating_sub(1);
            let column_end = (current_column + 1).min(width - 1);
            for neighbor_row in row_start..=row_end {
                for neighbor_column in column_start..=column_end {
                    let neighbor = neighbor_row * width + neighbor_column;
                    if !kept[neighbor] && self.values[neighbor] > SUPPORT_THRESHOLD {
                        kept[neighbor] = true;
                        stack.push(neighbor);
                    }
                }
            }
        }

        let mut exterior = vec![false; total_cells];
        let is_solid = |index: usize| kept[index] && self.values[index] >= FOREGROUND_THRESHOLD;
        for row in 0..height {
            for column in 0..width {
                let on_border = row == 0 || row == height - 1 || column == 0 || column == width - 1;
                if !on_border {
                    continue;
                }
                let index = row * width + column;
                if !is_solid(index) && !exterior[index] {
                    exterior[index] = true;
                    stack.push(index);
                }
            }
        }
        while let Some(current) = stack.pop() {
            let current_row = current / width;
            let current_column = current % width;
            if current_row > 0 {
                let neighbor = current - width;
                if !exterior[neighbor] && !is_solid(neighbor) {
                    exterior[neighbor] = true;
                    stack.push(neighbor);
                }
            }
            if current_row + 1 < height {
                let neighbor = current + width;
                if !exterior[neighbor] && !is_solid(neighbor) {
                    exterior[neighbor] = true;
                    stack.push(neighbor);
                }
            }
            if current_column > 0 {
                let neighbor = current - 1;
                if !exterior[neighbor] && !is_solid(neighbor) {
                    exterior[neighbor] = true;
                    stack.push(neighbor);
                }
            }
            if current_column + 1 < width {
                let neighbor = current + 1;
                if !exterior[neighbor] && !is_solid(neighbor) {
                    exterior[neighbor] = true;
                    stack.push(neighbor);
                }
            }
        }

        for index in 0..total_cells {
            let solid = kept[index] && self.values[index] >= FOREGROUND_THRESHOLD;
            if !exterior[index] && !solid {
                self.values[index] = 1.;
            } else if !kept[index] {
                self.values[index] = 0.;
            }
        }
    }
}

pub(crate) struct Axis {
    pub(crate) first: Vec<usize>,
    pub(crate) second: Vec<usize>,
    pub(crate) weight: Vec<f32>,
}

pub(crate) fn axis(output: usize, input: usize) -> Axis {
    let mut axis = Axis {
        first: Vec::with_capacity(output),
        second: Vec::with_capacity(output),
        weight: Vec::with_capacity(output),
    };
    for index in 0..output {
        let position = ((index as f32 + 0.5) * input as f32 / output as f32 - 0.5)
            .clamp(0., (input - 1) as f32);
        let first = position.floor() as usize;
        axis.first.push(first);
        axis.second.push((first + 1).min(input - 1));
        axis.weight.push(position - first as f32);
    }
    axis
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_keeps_flat_masks_and_interpolates_steps() {
        assert!(
            Mask::filled(4, 3, 0.7)
                .resampled(9, 5)
                .iter()
                .all(|&value| (value - 0.7).abs() < 1e-6)
        );
        let step = Mask::new(2, 1, vec![0., 1.]);
        assert_eq!(step.resampled(4, 1), vec![0., 0.25, 0.75, 1.]);
        let centre = Mask::from_fn(4, 2, |x, y| x + y);
        assert_eq!(
            centre.values,
            vec![0.375, 0.625, 0.875, 1.125, 0.875, 1.125, 1.375, 1.625]
        );
    }

    #[test]
    fn clean_shape_drops_small_islands_and_keeps_soft_fringe_touching_person() {
        let width = 32;
        let height = 20;
        let mut values = vec![0f32; width * height];
        for row in 4..16 {
            for column in 4..16 {
                values[row * width + column] = 1.;
            }
        }
        // Soft fringe touching the right edge of the main person block.
        for row in 6..14 {
            values[row * width + 16] = 0.25;
        }
        // Detached small noise island.
        for row in 2..4 {
            for column in 26..28 {
                values[row * width + column] = 0.9;
            }
        }
        let mut mask = Mask::new(width, height, values);
        mask.clean_shape();
        assert_eq!(mask.values[10 * width + 10], 1.);
        assert_eq!(mask.values[10 * width + 16], 0.25);
        assert_eq!(mask.values[2 * width + 26], 0.);
        assert_eq!(mask.values[3 * width + 27], 0.);
    }

    #[test]
    fn clean_shape_fills_enclosed_holes_without_touching_exterior_edges() {
        let width = 16;
        let height = 16;
        let mut values = vec![0f32; width * height];
        for row in 2..14 {
            for column in 2..14 {
                values[row * width + column] = 1.;
            }
        }
        // Enclosed 2x2 hole inside the person.
        for row in 7..9 {
            for column in 7..9 {
                values[row * width + column] = 0.;
            }
        }
        // Exterior soft border touching the person block.
        for column in 4..12 {
            values[width + column] = 0.3;
        }
        let mut mask = Mask::new(width, height, values);
        mask.clean_shape();
        assert_eq!(mask.values[7 * width + 7], 1.);
        assert_eq!(mask.values[8 * width + 8], 1.);
        assert_eq!(mask.values[width + 6], 0.3);
        assert_eq!(mask.values[0], 0.);
    }

    #[test]
    fn clean_shape_keeps_a_large_second_person_in_frame() {
        let width = 32;
        let height = 20;
        let mut values = vec![0f32; width * height];
        // First person (10x14 = 140 cells).
        for row in 3..17 {
            for column in 2..12 {
                values[row * width + column] = 1.;
            }
        }
        // Second person (8x14 = 112 cells, well above 15% of largest and 1% of frame).
        for row in 3..17 {
            for column in 18..26 {
                values[row * width + column] = 1.;
            }
        }
        // Tiny detached island (2x2 = 4 cells).
        for row in 0..2 {
            for column in 29..31 {
                values[row * width + column] = 0.95;
            }
        }
        let mut mask = Mask::new(width, height, values);
        mask.clean_shape();
        assert_eq!(mask.values[10 * width + 6], 1.);
        assert_eq!(mask.values[10 * width + 22], 1.);
        assert_eq!(mask.values[29], 0.);
        assert_eq!(mask.values[width + 30], 0.);
    }
}

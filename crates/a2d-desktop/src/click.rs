//! Whether a point is on the character.
//!
//! Pure geometry over what a model emits and where its pages show anything, so it
//! works for any model family and can be tested without a model.

use a2d_core::{BlendMode, RenderList, Vec2};
use a2d_render::Rgba8Image;

/// The side of the squares of texels that [`Shown`] tells apart.
const SQUARE: usize = 4;

/// The highest alpha that counts as nothing: 5%.
const FAINT: u8 = 12;

/// Where a texture page shows anything. Artwork has transparent margins inside its
/// meshes. The page itself is gone once it is uploaded; this takes a bit for every 64
/// of its bytes.
#[derive(Debug)]
pub struct Shown {
    width: usize,
    height: usize,
    squares: Vec<u8>,
}

impl Shown {
    pub fn of(page: &Rgba8Image) -> Shown {
        let (width, height) = (page.width as usize, page.height as usize);
        let columns = width.div_ceil(SQUARE);
        let mut squares = vec![0; (columns * height.div_ceil(SQUARE)).div_ceil(8)];
        for (y, row) in page.pixels.chunks_exact((width * 4).max(1)).enumerate() {
            for (x, texels) in row.chunks(SQUARE * 4).enumerate() {
                if texels.chunks_exact(4).any(|texel| texel[3] > FAINT) {
                    let square = y / SQUARE * columns + x;
                    squares[square / 8] |= 1 << (square % 8);
                }
            }
        }
        Shown { width, height, squares }
    }

    /// Whether the page shows anything at `uv`. Off the page its edge is drawn, and the
    /// conversion below stops there.
    // shortcut: a page that repeats is taken for one that does not; look at how it
    // wraps if a model with such pages turns up.
    fn at(&self, uv: Vec2) -> bool {
        if !uv.is_finite() {
            return true;
        }
        let square = |at: f32, size: usize| ((at * size as f32) as usize).min(size.saturating_sub(1)) / SQUARE;
        let square = square(uv.y, self.height) * self.width.div_ceil(SQUARE) + square(uv.x, self.width);
        self.squares.get(square / 8).is_none_or(|bits| bits & (1 << (square % 8)) != 0)
    }
}

/// Whether `point` lies on a visible part of any mesh in `list`.
///
/// `pages` says where each texture page shows anything, by texture id; a page that is
/// not in it, or is `None`, shows something everywhere.
///
/// `point` is in the same model space the meshes are emitted in (the space
/// `AnimatedModel::hit_test` takes). A mesh whose tint is fully transparent is
/// not visible and does not count, nor does a multiply mesh, which shows only on
/// top of another; clipping masks are not considered, so a point inside a
/// clipped-away part of a mesh still counts. A triangle on the
/// edge counts (a click exactly on the outline is on the character). Degenerate
/// triangles, indices out of range, and a non-finite point are never a hit.
pub fn point_on_character(list: &RenderList, pages: &[Option<Shown>], point: Vec2) -> bool {
    if !point.is_finite() {
        return false;
    }
    list.meshes().iter().filter(|m| m.color.a > 0.0 && m.blend_mode != BlendMode::Multiply).any(|mesh| {
        let page = pages.get(mesh.texture.0 as usize).and_then(Option::as_ref);
        mesh.indices.chunks_exact(3).any(|tri| {
            let corner = |i: u16| mesh.vertices.get(usize::from(i)).copied();
            let (Some(a), Some(b), Some(c)) = (corner(tri[0]), corner(tri[1]), corner(tri[2])) else { return false };
            let Some(weights) = in_triangle(point, a, b, c) else { return false };
            let uv = |i: usize| mesh.uvs.get(usize::from(tri[i])).map(|uv| *uv * weights[i]);
            match (page, uv(0), uv(1), uv(2)) {
                (Some(page), Some(a), Some(b), Some(c)) => page.at(a + b + c),
                _ => true,
            }
        })
    })
}

/// Edge function: positive on one side of `a -> b`, negative on the other.
fn side(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x)
}

/// How much each corner counts at `p`, which adds up to one. `None` outside.
fn in_triangle(p: Vec2, a: Vec2, b: Vec2, c: Vec2) -> Option<[f32; 3]> {
    let (d1, d2, d3) = (side(p, a, b), side(p, b, c), side(p, c, a));
    if !(d1.is_finite() && d2.is_finite() && d3.is_finite()) {
        return None;
    }
    // Zero area has no inside; a sliver would otherwise pass for any point on
    // its line.
    let area = side(c, a, b);
    if area == 0.0 {
        return None;
    }
    let negative = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let positive = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    (!(negative && positive)).then(|| [d2, d3, d1].map(|d| d / area))
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2d_core::{RenderMesh, Rgba};

    fn mesh(vertices: Vec<Vec2>, indices: Vec<u16>, alpha: f32) -> RenderMesh {
        RenderMesh {
            uvs: vec![Vec2::ZERO; vertices.len()],
            vertices,
            indices,
            color: Rgba { r: 1.0, g: 1.0, b: 1.0, a: alpha },
            ..Default::default()
        }
    }

    fn list_of(meshes: Vec<RenderMesh>) -> RenderList {
        let mut list = RenderList::new();
        for m in meshes {
            list.push_mesh(m);
        }
        list
    }

    fn square() -> RenderMesh {
        mesh(
            vec![Vec2::new(0.0, 0.0), Vec2::new(10.0, 0.0), Vec2::new(10.0, 10.0), Vec2::new(0.0, 10.0)],
            vec![0, 1, 2, 2, 3, 0],
            1.0,
        )
    }

    #[test]
    fn a_point_inside_a_triangle_is_on_the_character() {
        let list = list_of(vec![square()]);
        assert!(point_on_character(&list, &[], Vec2::new(5.0, 5.0)));
        assert!(point_on_character(&list, &[], Vec2::new(9.0, 1.0)), "first triangle");
        assert!(point_on_character(&list, &[], Vec2::new(1.0, 9.0)), "second triangle");
    }

    #[test]
    fn a_point_outside_every_triangle_is_not() {
        let list = list_of(vec![square()]);
        assert!(!point_on_character(&list, &[], Vec2::new(11.0, 5.0)));
        assert!(!point_on_character(&list, &[], Vec2::new(-0.5, 5.0)));
        assert!(!point_on_character(&RenderList::new(), &[], Vec2::new(5.0, 5.0)));
    }

    #[test]
    fn the_outline_counts_and_the_winding_does_not_matter() {
        let list = list_of(vec![square()]);
        assert!(point_on_character(&list, &[], Vec2::new(0.0, 5.0)));
        assert!(point_on_character(&list, &[], Vec2::new(10.0, 10.0)));
        let reversed = mesh(vec![Vec2::new(0.0, 0.0), Vec2::new(0.0, 10.0), Vec2::new(10.0, 0.0)], vec![0, 1, 2], 1.0);
        assert!(point_on_character(&list_of(vec![reversed]), &[], Vec2::new(2.0, 2.0)));
    }

    #[test]
    fn a_hole_between_meshes_is_not_a_hit() {
        let left = mesh(vec![Vec2::new(0.0, 0.0), Vec2::new(2.0, 0.0), Vec2::new(0.0, 2.0)], vec![0, 1, 2], 1.0);
        let right = mesh(vec![Vec2::new(8.0, 0.0), Vec2::new(10.0, 0.0), Vec2::new(10.0, 2.0)], vec![0, 1, 2], 1.0);
        let list = list_of(vec![left, right]);
        assert!(point_on_character(&list, &[], Vec2::new(0.5, 0.5)));
        assert!(point_on_character(&list, &[], Vec2::new(9.5, 0.5)));
        assert!(!point_on_character(&list, &[], Vec2::new(5.0, 1.0)));
    }

    #[test]
    fn a_transparent_mesh_does_not_count() {
        let list = list_of(vec![mesh(square().vertices, vec![0, 1, 2, 2, 3, 0], 0.0)]);
        assert!(!point_on_character(&list, &[], Vec2::new(5.0, 5.0)));
    }

    /// A page of `width` by `height` texels that shows something only at `texel`.
    fn dot(width: u32, height: u32, texel: (u32, u32), alpha: u8) -> Shown {
        let mut page = Rgba8Image::solid(width, height, [255, 255, 255, 0]);
        page.pixels[((texel.1 * width + texel.0) * 4 + 3) as usize] = alpha;
        Shown::of(&page)
    }

    #[test]
    fn the_transparent_margin_of_a_picture_does_not_count() {
        let uvs = vec![Vec2::new(0.0, 0.0), Vec2::new(1.0, 0.0), Vec2::new(1.0, 1.0), Vec2::new(0.0, 1.0)];
        let picture = RenderMesh { uvs, ..square() };
        let on = |page: Option<Shown>, x: f32, y: f32| {
            point_on_character(&list_of(vec![picture.clone()]), &[page], Vec2::new(x, y))
        };
        // A unit of the mesh is four texels wide and two high.
        for (x, y) in [(9.5, 1.5), (8.1, 0.1), (9.9, 1.9)] {
            assert!(on(Some(dot(40, 20, (37, 2), 255)), x, y) == (x > 9.0 && y < 2.0), "{x} {y}");
        }
        assert!(!on(Some(dot(40, 20, (37, 2), 255)), 1.5, 9.5), "the other triangle");
        assert!(on(Some(dot(40, 20, (0, 19), 255)), 0.5, 9.5));
        assert!(!on(Some(dot(40, 20, (37, 2), FAINT)), 9.5, 1.5), "too faint to see");
        assert!(on(None, 1.5, 9.5), "a page without an image is drawn as a solid colour");
    }

    #[test]
    fn a_page_is_read_up_to_its_edges_which_go_on_beyond() {
        // Not a multiple of the squares: the last ones are smaller.
        let corner = dot(9, 5, (8, 4), 255);
        assert!(corner.at(Vec2::new(1.0, 1.0)) && corner.at(Vec2::new(0.95, 0.9)));
        assert!(!corner.at(Vec2::ZERO) && !corner.at(Vec2::new(0.5, 1.0)) && !corner.at(Vec2::new(1.0, 0.5)));
        assert!(!dot(9, 5, (8, 0), 255).at(Vec2::new(0.0, 1.0)), "the end of a row is not the start of the next");
        assert!(corner.at(Vec2::new(1.5, 1.2)) && corner.at(Vec2::new(0.95, 7.0)));
        assert!(!corner.at(Vec2::new(1.5, 0.5)) && !corner.at(Vec2::new(-0.1, 1.0)));
        assert!(corner.at(Vec2::new(f32::NAN, 0.5)), "no place to look at");
    }

    #[test]
    fn a_shadow_counts_only_where_it_falls_on_something() {
        let shadow = RenderMesh { blend_mode: BlendMode::Multiply, ..square() };
        assert!(!point_on_character(&list_of(vec![shadow.clone()]), &[], Vec2::new(5.0, 5.0)));
        assert!(point_on_character(&list_of(vec![square(), shadow]), &[], Vec2::new(5.0, 5.0)));
    }

    #[test]
    fn a_flat_triangle_and_a_non_finite_point_are_never_a_hit() {
        let flat = mesh(vec![Vec2::new(0.0, 0.0), Vec2::new(5.0, 0.0), Vec2::new(10.0, 0.0)], vec![0, 1, 2], 1.0);
        assert!(!point_on_character(&list_of(vec![flat]), &[], Vec2::new(5.0, 0.0)));
        assert!(!point_on_character(&list_of(vec![square()]), &[], Vec2::new(f32::NAN, 1.0)));
    }
}

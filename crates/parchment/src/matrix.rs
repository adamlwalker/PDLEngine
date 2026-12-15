//! User-to-device matrices. A point is transformed by `x' = a x + c y + e`.

use crate::error::{language, Result};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrix {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Matrix {
    pub const fn identity() -> Self {
        Self { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.0, f: 0.0 }
    }

    pub fn translate(tx: f64, ty: f64) -> Self {
        Self { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: tx, f: ty }
    }

    pub fn scale(sx: f64, sy: f64) -> Self {
        Self { a: sx, b: 0.0, c: 0.0, d: sy, e: 0.0, f: 0.0 }
    }

    pub fn rotate_deg(degrees: f64) -> Self {
        let r = degrees.to_radians();
        let (s, c) = r.sin_cos();
        Self { a: c, b: s, c: -s, d: c, e: 0.0, f: 0.0 }
    }

    /// `self` is applied after `rhs` (`self × rhs`).
    pub fn mul(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            e: self.a * rhs.e + self.c * rhs.f + self.e,
            f: self.b * rhs.e + self.d * rhs.f + self.f,
        }
    }

    pub fn transform(self, x: f64, y: f64) -> (f64, f64) {
        (self.a * x + self.c * y + self.e, self.b * x + self.d * y + self.f)
    }

    pub fn det(self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    pub fn is_singular(self) -> bool {
        !self.det().is_finite() || self.det().abs() < 1e-12
    }

    pub fn inverse(self) -> Result<Self> {
        if self.is_singular() {
            return Err(language("E-singular-matrix", "the current matrix is singular"));
        }
        let det = self.det();
        Ok(Self {
            a: self.d / det,
            b: -self.b / det,
            c: -self.c / det,
            d: self.a / det,
            e: (self.c * self.f - self.d * self.e) / det,
            f: (self.b * self.e - self.a * self.f) / det,
        })
    }

    pub fn ensure_invertible(self) -> Result<()> {
        if self.is_singular() {
            Err(language("E-singular-matrix", "the current matrix is singular"))
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_transforms() {
        crate::covers!("FG11-REQ-002", "SHR-002");
    }

    #[test]
    fn translate_then_scale() {
        let m = Matrix::scale(2.0, 3.0).mul(Matrix::translate(4.0, 5.0));
        let (x, y) = m.transform(1.0, 1.0);
        assert!((x - 10.0).abs() < 1e-9);
        assert!((y - 18.0).abs() < 1e-9);
        let back = m.inverse().unwrap().transform(x, y);
        assert!((back.0 - 1.0).abs() < 1e-9);
        assert!((back.1 - 1.0).abs() < 1e-9);
    }

    #[test]
    fn singular_matrix_is_rejected() {
        assert!(Matrix::scale(0.0, 1.0).inverse().is_err());
    }
}

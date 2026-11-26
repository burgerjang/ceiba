"""Cart lines, the item subtotal, the shipping fee and the total. All amounts are whole won."""
from dataclasses import dataclass

SHIPPING_FEE = 3000
FREE_SHIPPING_FROM = 30000


@dataclass
class Line:
    name: str
    price: int
    qty: int


class Cart:
    def __init__(self):
        self.lines = []

    def add(self, name, price, qty=1):
        """Adds qty of an item; the same name joins the line that is already there."""
        if price < 0 or qty <= 0:
            raise ValueError("price must be 0 or more and qty must be 1 or more")
        for line in self.lines:
            if line.name == name:
                line.qty += qty
                return
        self.lines.append(Line(name, price, qty))

    def remove(self, name, qty=1):
        """Takes qty of an item out of the cart."""
        for line in self.lines:
            if line.name == name:
                line.qty -= qty
                if line.qty <= 0:
                    self.lines.remove(line)
                return
        raise KeyError(name)

    def subtotal(self):
        """The price of all items, without shipping."""
        return sum(line.price * line.qty for line in self.lines)

    def shipping(self):
        """The shipping fee; an empty cart ships nothing, and a large order ships free."""
        if not self.lines:
            return 0
        return 0 if self.subtotal() >= FREE_SHIPPING_FROM else SHIPPING_FEE

    def total(self, coupon=None):
        """What the customer pays."""
        subtotal = self.subtotal()
        if coupon is None:
            discount = 0
        elif coupon == "SAVE10":
            discount = subtotal // 10
        else:
            raise ValueError(coupon)
        return subtotal - discount + self.shipping()

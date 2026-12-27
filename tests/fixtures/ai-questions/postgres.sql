-- The tables of the questions for the AI agent. src/studio/agent/tests/questions/shop.rs fills them.
CREATE TABLE customers (
  id INT PRIMARY KEY,
  name VARCHAR(40) NOT NULL,
  email VARCHAR(80) NOT NULL UNIQUE,
  city VARCHAR(20),
  level VARCHAR(10) NOT NULL,
  referred_by INT REFERENCES customers(id),
  profile JSONB,
  created_at DATE NOT NULL
);

CREATE TABLE categories (
  id INT PRIMARY KEY,
  name VARCHAR(20) NOT NULL,
  parent_id INT,
  FOREIGN KEY (parent_id) REFERENCES categories(id)
);

CREATE TABLE products (
  id INT PRIMARY KEY,
  name VARCHAR(40) NOT NULL,
  category_id INT NOT NULL,
  price DECIMAL(10, 2) NOT NULL,
  is_active INT NOT NULL,
  FOREIGN KEY (category_id) REFERENCES categories(id)
);

CREATE TABLE orders (
  id INT PRIMARY KEY,
  order_no VARCHAR(20) NOT NULL UNIQUE,
  customer_id INT NOT NULL,
  status VARCHAR(12) NOT NULL,
  channel INT NOT NULL,
  ordered_at TIMESTAMP NOT NULL,
  shipped_at TIMESTAMP,
  discount DECIMAL(10, 2) NOT NULL,
  total DECIMAL(10, 2) NOT NULL,
  FOREIGN KEY (customer_id) REFERENCES customers(id)
);

CREATE TABLE order_items (
  order_id INT NOT NULL,
  line_no INT NOT NULL,
  product_id INT NOT NULL,
  quantity INT NOT NULL,
  unit_price DECIMAL(10, 2) NOT NULL,
  PRIMARY KEY (order_id, line_no),
  FOREIGN KEY (order_id) REFERENCES orders(id),
  FOREIGN KEY (product_id) REFERENCES products(id)
);

CREATE TABLE payments (
  id INT PRIMARY KEY,
  order_id INT NOT NULL,
  method VARCHAR(10) NOT NULL,
  amount DECIMAL(10, 2) NOT NULL,
  paid_at TIMESTAMP NOT NULL
);

CREATE TABLE refunds (
  id INT PRIMARY KEY,
  order_id INT NOT NULL,
  amount DECIMAL(10, 2) NOT NULL,
  refunded_at TIMESTAMP NOT NULL,
  FOREIGN KEY (order_id) REFERENCES orders(id)
);

CREATE TABLE inventory (
  product_id INT NOT NULL,
  warehouse VARCHAR(20) NOT NULL,
  quantity INT NOT NULL,
  PRIMARY KEY (product_id, warehouse)
);

CREATE TABLE employees (
  id INT PRIMARY KEY,
  name VARCHAR(20) NOT NULL,
  title VARCHAR(20) NOT NULL,
  manager_id INT,
  FOREIGN KEY (manager_id) REFERENCES employees(id)
);

CREATE TABLE tmp_orders_2024 (
  id INT,
  customer_id INT,
  amount DECIMAL(10, 2),
  note VARCHAR(40)
);

CREATE INDEX idx_customers_name ON customers (name);

CREATE INDEX idx_orders_customer ON orders (customer_id);

CREATE INDEX idx_orders_date ON orders (ordered_at);

CREATE VIEW order_summary AS
  SELECT o.id, o.order_no, c.name AS customer, o.status, o.total
  FROM orders o JOIN customers c ON c.id = o.customer_id;

COMMENT ON COLUMN orders.channel IS '1=网站 2=小程序 3=门店';

CREATE INDEX idx_orders_open ON orders (customer_id, ordered_at) WHERE status = 'pending';

CREATE SCHEMA archive;

CREATE TABLE archive.orders (
  id INT PRIMARY KEY,
  customer_id INT NOT NULL,
  total DECIMAL(10, 2) NOT NULL
);

INSERT INTO archive.orders SELECT n, n, n * 10 FROM generate_series(1, 37) AS n;
